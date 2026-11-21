//go:build linux || android

package boot

import (
	"context"
	"fmt"
	"net"
	"os"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/gateway"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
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
	stack := r.Kernel.RootNetworkNamespace().Stack().(*netstack.Stack).Stack
	guest, endpoint, err := gateway.DialTCP(dialCtx, stack, tcpip.FullAddress{Addr: header.IPv4Loopback, Port: port})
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
		if err := gateway.Relay(ctx, host, guest, endpoint); err != nil {
			log.Debugf("boot: 容器 %q 的 TCP 转发结束: %v", r.ID, err)
		}
	}()
	return fd, nil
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
