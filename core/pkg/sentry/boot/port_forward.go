//go:build linux || android

package boot

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/waiter"
)

// A guest firewall can drop SYNs. Bound only the dial because the Binder
// caller does not own a cancellation FD until the connection is returned.
const loopbackConnectTimeout = 5 * time.Second

// ConnectLoopbackTCP transfers one end of a duplex Unix socket. The relay
// owns the other end and the guest TCP endpoint until both directions finish.
func (r *Runtime) ConnectLoopbackTCP(caller context.Context, port uint16) (int, error) {
	ctx, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return -1, err
	}
	dialCtx, cancel := context.WithTimeout(ctx, loopbackConnectTimeout)
	guest, endpoint, err := r.dialLoopbackTCP(dialCtx, port)
	cancel()
	if err != nil {
		finish()
		return -1, fmt.Errorf("boot: 连接容器 %q 的 127.0.0.1:%d: %w", r.ID, port, err)
	}
	host, fd, err := r.forwardSocket()
	if err != nil {
		endpoint.Abort()
		_ = guest.Close()
		finish()
		return -1, err
	}
	go func() {
		defer finish()
		r.relayTCP(ctx, host, guest, endpoint)
	}()
	return fd, nil
}

func (r *Runtime) dialLoopbackTCP(ctx context.Context, port uint16) (*gonet.TCPConn, tcpip.Endpoint, error) {
	if err := ctx.Err(); err != nil {
		return nil, nil, err
	}
	stack := r.Kernel.RootNetworkNamespace().Stack().(*netstack.Stack).Stack
	var queue waiter.Queue
	endpoint, tcpErr := stack.NewEndpoint(tcp.ProtocolNumber, ipv4.ProtocolNumber, &queue)
	if tcpErr != nil {
		return nil, nil, fmt.Errorf("创建 TCP 端点: %v", tcpErr)
	}
	entry, ready := waiter.NewChannelEntry(waiter.WritableEvents)
	queue.EventRegister(&entry)
	defer queue.EventUnregister(&entry)
	tcpErr = endpoint.Connect(tcpip.FullAddress{Addr: header.IPv4Loopback, Port: port})
	if _, connecting := tcpErr.(*tcpip.ErrConnectStarted); connecting {
		select {
		case <-ctx.Done():
			endpoint.Abort()
			endpoint.Close()
			return nil, nil, ctx.Err()
		case <-ready:
			tcpErr = endpoint.LastError()
		}
	}
	if tcpErr != nil {
		endpoint.Close()
		return nil, nil, fmt.Errorf("%v", tcpErr)
	}
	return gonet.NewTCPConn(&queue, endpoint), endpoint, nil
}

func (r *Runtime) forwardSocket() (*net.UnixConn, int, error) {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, -1, fmt.Errorf("boot: 容器 %q 的转发 socket: %w", r.ID, err)
	}
	file := os.NewFile(uintptr(fds[0]), "port-forward")
	connection, err := net.FileConn(file)
	_ = file.Close()
	if err != nil {
		_ = unix.Close(fds[1])
		return nil, -1, fmt.Errorf("boot: 容器 %q 的转发连接: %w", r.ID, err)
	}
	return connection.(*net.UnixConn), fds[1], nil
}

func (r *Runtime) relayTCP(ctx context.Context, host *net.UnixConn, guest *gonet.TCPConn, endpoint tcpip.Endpoint) {
	defer func() { _ = host.Close() }()
	defer func() { _ = guest.Close() }()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	interrupted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() {
		_ = host.Close()
		_ = guest.SetDeadline(time.Now())
		close(interrupted)
	})
	stopOnError := func(err error) {
		if err != nil && ctx.Err() == nil {
			log.Debugf("boot: 容器 %q 的 TCP 转发结束: %v", r.ID, err)
			cancel()
		}
	}
	guestOutputDone := make(chan struct{})
	var pumps sync.WaitGroup
	pumps.Go(func() {
		_, err := io.Copy(host, guest)
		close(guestOutputDone)
		if err == nil {
			err = host.CloseWrite()
		}
		stopOnError(err)
	})
	pumps.Go(func() {
		_, err := io.Copy(guest, host)
		if err == nil {
			err = guest.CloseWrite()
		}
		if err != nil {
			stopOnError(err)
			return
		}
		if err := r.waitForSocketClose(host); err != nil {
			stopOnError(err)
			return
		}
		select {
		case <-guestOutputDone:
		default:
			cancel()
		}
	})
	pumps.Wait()
	if !stop() {
		<-interrupted
	}
	if ctx.Err() != nil {
		endpoint.Abort()
	}
}

func (*Runtime) waitForSocketClose(socket *net.UnixConn) error {
	raw, err := socket.SyscallConn()
	if err != nil {
		return err
	}
	// Once Read sees EOF, check for hangup rather than readability. RawConn
	// parks in Go's poller until the peer closes or our goroutine closes socket.
	var pollErr error
	err = raw.Read(func(fd uintptr) bool {
		var n int
		n, pollErr = unix.Poll([]unix.PollFd{{Fd: int32(fd)}}, 0)
		return n != 0 || pollErr != nil
	})
	return errors.Join(err, pollErr)
}
