//go:build linux || android

package boot

import (
	"context"
	"fmt"
	"net"
	"net/netip"
	"os"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// A guest firewall can drop SYNs. Bound only the dial because the Binder
// caller does not own a cancellation FD until the connection is returned.
const connectTimeout = 5 * time.Second

// maxDatagram is the largest UDP payload that a connection relays.
const maxDatagram = 65535

// Connect connects from the initial network namespace to address, as a
// process in the namespace would, and transfers one end of a Unix socket
// pair: a stream for "tcp", which the caller can half-close, and a
// SOCK_SEQPACKET socket with one message per datagram for "udp". The relay
// owns the other end and the netstack endpoint until the caller closes its
// end.
func (r *Runtime) Connect(caller context.Context, network string, address netip.AddrPort) (int, error) {
	ctx, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return -1, err
	}
	var fd int
	var relay func()
	if ns, ok := r.Kernel.RootNetworkNamespace().Stack().(*netstack.Stack); ok {
		s := ns.Stack
		remote := tcpip.FullAddress{Addr: address.Addr(), Port: address.Port()}
		switch network {
		case "tcp":
			fd, relay, err = r.connectTCP(ctx, s, remote)
		case "udp":
			fd, relay, err = connectUDP(ctx, s, remote, address.Addr())
		default:
			err = fmt.Errorf("不支持 %q 网络", network)
		}
	} else {
		switch network {
		case "tcp":
			fd, relay, err = r.connectHostTCP(ctx, address)
		case "udp":
			fd, relay, err = r.connectHostUDP(ctx, address)
		default:
			err = fmt.Errorf("不支持 %q 网络", network)
		}
	}
	if err != nil {
		finish()
		return -1, fmt.Errorf("boot: 容器 %q 连接 %s %v: %w", r.ID, network, address, err)
	}
	go func() {
		defer finish()
		relay()
	}()
	return fd, nil
}

func (r *Runtime) connectTCP(ctx context.Context, s *stack.Stack, remote tcpip.FullAddress) (int, func(), error) {
	dialCtx, cancel := context.WithTimeout(ctx, connectTimeout)
	guest, endpoint, err := gateway.DialTCP(dialCtx, s, remote)
	cancel()
	if err != nil {
		return -1, nil, err
	}
	host, fd, err := socketPair(unix.SOCK_STREAM)
	if err != nil {
		endpoint.Abort()
		_ = guest.Close()
		return -1, nil, err
	}
	return fd, func() {
		if err := gateway.Relay(ctx, host, guest, endpoint); err != nil {
			log.Debugf("boot: 容器 %q 到 %v:%d 的 TCP 转发结束: %v", r.ID, remote.Addr, remote.Port, err)
		}
	}, nil
}

func connectUDP(ctx context.Context, s *stack.Stack, remote tcpip.FullAddress, address netip.Addr) (int, func(), error) {
	guest, err := gonet.DialUDP(s, nil, &remote, protocolOf(address))
	if err != nil {
		return -1, nil, err
	}
	host, fd, err := socketPair(unix.SOCK_SEQPACKET)
	if err != nil {
		_ = guest.Close()
		return -1, nil, err
	}
	return fd, func() { relayDatagrams(ctx, host, guest) }, nil
}

func (r *Runtime) hostDialer(address netip.Addr) (net.Dialer, error) {
	var dialer net.Dialer
	if r.hostBinder == nil || address.IsLoopback() || address.IsUnspecified() {
		return dialer, nil
	}
	binding := r.hostBinder.Load()
	if !binding.Pinned {
		return dialer, nil
	}
	if binding.Handle == 0 {
		return dialer, unix.ENETUNREACH
	}
	dialer.Control = binding.DialControl()
	return dialer, nil
}

func (r *Runtime) connectHostTCP(ctx context.Context, address netip.AddrPort) (int, func(), error) {
	dialer, err := r.hostDialer(address.Addr().Unmap())
	if err != nil {
		return -1, nil, err
	}
	dialCtx, cancel := context.WithTimeout(ctx, connectTimeout)
	raw, err := dialer.DialContext(dialCtx, "tcp", address.String())
	cancel()
	if err != nil {
		return -1, nil, err
	}
	target := raw.(*net.TCPConn)
	host, fd, err := socketPair(unix.SOCK_STREAM)
	if err != nil {
		_ = target.Close()
		return -1, nil, err
	}
	return fd, func() { gateway.RelayHost(ctx, host, target) }, nil
}

func (r *Runtime) connectHostUDP(ctx context.Context, address netip.AddrPort) (int, func(), error) {
	dialer, err := r.hostDialer(address.Addr().Unmap())
	if err != nil {
		return -1, nil, err
	}
	target, err := dialer.DialContext(ctx, "udp", address.String())
	if err != nil {
		return -1, nil, err
	}
	host, fd, err := socketPair(unix.SOCK_SEQPACKET)
	if err != nil {
		_ = target.Close()
		return -1, nil, err
	}
	return fd, func() { relayDatagrams(ctx, host, target) }, nil
}

// relayDatagrams copies datagrams both ways until the caller closes its end,
// which reads as an empty message, or ctx ends.
func relayDatagrams(ctx context.Context, host *net.UnixConn, guest net.Conn) {
	stop := context.AfterFunc(ctx, func() { _ = host.Close() })
	defer stop()
	var replies sync.WaitGroup
	replies.Go(func() {
		buf := make([]byte, maxDatagram)
		for {
			n, err := guest.Read(buf)
			if err != nil {
				return
			}
			if _, err := host.Write(buf[:n]); err != nil {
				return
			}
		}
	})
	buf := make([]byte, maxDatagram)
	for {
		n, err := host.Read(buf)
		if err != nil || n == 0 {
			break
		}
		// A datagram that the guest stack cannot send is lost, as on a network.
		_, _ = guest.Write(buf[:n])
	}
	_ = guest.Close() // Ends the replies.
	replies.Wait()
	_ = host.Close()
}

// socketPair returns one end of a Unix socket pair of the given type as a
// connection and the other end as an FD.
func socketPair(kind int) (*net.UnixConn, int, error) {
	fds, err := unix.Socketpair(unix.AF_UNIX, kind|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, -1, fmt.Errorf("转发 socket: %w", err)
	}
	file := os.NewFile(uintptr(fds[0]), "connect")
	connection, err := net.FileConn(file)
	_ = file.Close()
	if err != nil {
		_ = unix.Close(fds[1])
		return nil, -1, fmt.Errorf("转发连接: %w", err)
	}
	return connection.(*net.UnixConn), fds[1], nil
}
