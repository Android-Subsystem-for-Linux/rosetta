//go:build linux || android

package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/waiter"
)

// HostConn 是 Relay 的 Android 端：TCP 或 Unix 流 socket。
type HostConn interface {
	net.Conn
	CloseWrite() error
	SyscallConn() (syscall.RawConn, error)
}

// DialTCP 用 s 的新端点连接 remote，并返回端点供 Relay 复位连接。地址族
// 由 remote 的地址长度决定。
func DialTCP(ctx context.Context, s *stack.Stack, remote tcpip.FullAddress) (*gonet.TCPConn, tcpip.Endpoint, error) {
	if err := ctx.Err(); err != nil {
		return nil, nil, err
	}
	protocol := ipv4.ProtocolNumber
	if remote.Addr.Is6() {
		protocol = ipv6.ProtocolNumber
	}
	var queue waiter.Queue
	endpoint, tcpErr := s.NewEndpoint(tcp.ProtocolNumber, protocol, &queue)
	if tcpErr != nil {
		return nil, nil, fmt.Errorf("创建 TCP 端点: %v", tcpErr)
	}
	entry, ready := waiter.NewChannelEntry(waiter.WritableEvents)
	queue.EventRegister(&entry)
	defer queue.EventUnregister(&entry)
	tcpErr = endpoint.Connect(remote)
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
		return nil, nil, errors.New(tcpErr.String())
	}
	return gonet.NewTCPConn(&queue, endpoint), endpoint, nil
}

const relayBufSize = 128 << 10

var relayBufPool = sync.Pool{
	New: func() any {
		buf := make([]byte, relayBufSize)
		return &buf
	},
}

// writerOnly 屏蔽 *net.TCPConn.ReadFrom，避免 io.CopyBuffer 在 splice 不可用时
// 绕过外部 128 KiB 缓冲并退回标准库 32 KiB 堆分配。
type writerOnly struct{ io.Writer }

// Relay 双向复制 host 与 guest，直到两侧各自发出 EOF 且 host 挂断。出错、
// host 在 guest 输出结束前挂断或 ctx 取消时复位两侧：guest 端点发 RST，
// TCP 的 host 以 SO_LINGER 0 关闭。Relay 拥有并关闭两个连接，返回提前结束
// 转发的错误；ctx 取消不算错误。
func Relay(ctx context.Context, host HostConn, guest *gonet.TCPConn, endpoint tcpip.Endpoint) error {
	defer func() { _ = host.Close() }()
	defer func() { _ = guest.Close() }()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	interrupted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() {
		if tcpHost, ok := host.(*net.TCPConn); ok {
			_ = tcpHost.SetLinger(0) // 复位：随后的 Close 发 RST。
		}
		_ = host.Close()
		_ = guest.SetDeadline(time.Now())
		close(interrupted)
	})
	var failure error
	var failed sync.Once
	stopOnError := func(err error) {
		if err != nil && ctx.Err() == nil {
			failed.Do(func() { failure = err })
			cancel()
		}
	}
	guestOutputDone := make(chan struct{})
	var pumps sync.WaitGroup
	pumps.Go(func() {
		bp := relayBufPool.Get().(*[]byte)
		defer relayBufPool.Put(bp)
		_, err := io.CopyBuffer(writerOnly{host}, guest, *bp)
		close(guestOutputDone)
		if err == nil {
			err = host.CloseWrite()
		}
		stopOnError(err)
	})
	pumps.Go(func() {
		bp := relayBufPool.Get().(*[]byte)
		defer relayBufPool.Put(bp)
		_, err := io.CopyBuffer(guest, host, *bp)
		if err == nil {
			err = guest.CloseWrite()
		}
		if err != nil {
			stopOnError(err)
			return
		}
		if err := waitForHangup(host); err != nil {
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
	return failure
}

// RelayHost 双向复制调用方 Unix 流 socket 与宿主 TCP 连接，处理半关闭并在调用方
// 完全挂断或 ctx 取消时主动中断对端，避免静默远端阻塞回收。
func RelayHost(ctx context.Context, host *net.UnixConn, target *net.TCPConn) {
	defer func() { _ = host.Close() }()
	defer func() { _ = target.Close() }()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	interrupted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() {
		_ = target.SetLinger(0)
		_ = target.Close()
		_ = host.Close()
		close(interrupted)
	})
	targetOutputDone := make(chan struct{})
	var pumps sync.WaitGroup
	pumps.Go(func() {
		bp := relayBufPool.Get().(*[]byte)
		defer relayBufPool.Put(bp)
		_, err := io.CopyBuffer(writerOnly{host}, target, *bp)
		close(targetOutputDone)
		if err == nil {
			err = host.CloseWrite()
		}
		if err != nil {
			cancel()
		}
	})
	pumps.Go(func() {
		bp := relayBufPool.Get().(*[]byte)
		defer relayBufPool.Put(bp)
		_, err := io.CopyBuffer(writerOnly{target}, host, *bp)
		if err == nil {
			err = target.CloseWrite()
		}
		if err != nil {
			cancel()
			return
		}
		if err := waitForHangup(host); err != nil {
			cancel()
			return
		}
		select {
		case <-targetOutputDone:
		default:
			cancel()
		}
	})
	pumps.Wait()
	if !stop() {
		<-interrupted
	}
}

// waitForHangup 在 host 读到 EOF 后等待它挂断：不请求事件的 poll 只报告
// POLLHUP 与 POLLERR。RawConn 停在 Go 的 poller 中，直到对端关闭或本地
// 关闭 socket。
func waitForHangup(socket HostConn) error {
	raw, err := socket.SyscallConn()
	if err != nil {
		return err
	}
	var pollErr error
	err = raw.Read(func(fd uintptr) bool {
		var n int
		n, pollErr = unix.Poll([]unix.PollFd{{Fd: int32(fd)}}, 0)
		return n != 0 || pollErr != nil
	})
	return errors.Join(err, pollErr)
}
