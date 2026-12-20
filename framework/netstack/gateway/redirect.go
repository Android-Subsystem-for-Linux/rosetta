//go:build linux || android

package gateway

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/netip"
	"sync"
	"time"

	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/waiter"
)

// Redirect 把 guest 在一个 netstack 上发往某个地址的 TCP 连接或 UDP 报文
// 转给 Android 上的服务，相当于 guest 网络命名空间里一条 DNAT 到宿主服务的
// 规则；Android 上的服务看到的客户端是 Sentry 的 socket。UDP 的每个 guest
// 来源对应一个 Android socket，按 conntrack 的规则老化。
type Redirect struct {
	cancel   context.CancelFunc
	listener io.Closer
	active   sync.WaitGroup
}

// redirectBacklog 是 TCP 监听的队列长度，取 Linux 的 SOMAXCONN。
const redirectBacklog = 4096

// NewRedirect 在 s 上监听 guest，把收到的连接或报文转给 host。network 是
// tcp 或 udp。
func NewRedirect(s *stack.Stack, network string, guest tcpip.FullAddress, protocol tcpip.NetworkProtocolNumber, host netip.AddrPort) (*Redirect, error) {
	ctx, cancel := context.WithCancel(context.Background())
	r := &Redirect{cancel: cancel}
	switch network {
	case "tcp":
		var queue waiter.Queue
		endpoint, tcpErr := s.NewEndpoint(tcp.ProtocolNumber, protocol, &queue)
		if tcpErr != nil {
			cancel()
			return nil, fmt.Errorf("gateway: 创建 TCP 端点: %v", tcpErr)
		}
		if tcpErr := endpoint.Bind(guest); tcpErr != nil {
			endpoint.Close()
			cancel()
			return nil, fmt.Errorf("gateway: 绑定 %v:%d: %v", guest.Addr, guest.Port, tcpErr)
		}
		if tcpErr := endpoint.Listen(redirectBacklog); tcpErr != nil {
			endpoint.Close()
			cancel()
			return nil, fmt.Errorf("gateway: 监听 %v:%d: %v", guest.Addr, guest.Port, tcpErr)
		}
		r.listener = closerFunc(func() error { endpoint.Close(); return nil })
		r.active.Go(func() { r.acceptTCP(ctx, endpoint, &queue, host) })
	case "udp":
		conn, err := gonet.DialUDP(s, &guest, nil, protocol)
		if err != nil {
			cancel()
			return nil, fmt.Errorf("gateway: 监听 %v:%d: %w", guest.Addr, guest.Port, err)
		}
		r.listener = conn
		forward := NewUDPForwarder(UDPForwarderConfig{
			Epoch: time.Now(),
			Spawn: func(fn func()) bool { r.active.Go(fn); return true },
			Read: func(buf []byte) (int, netip.AddrPort, error) {
				size, from, err := conn.ReadFrom(buf)
				if err != nil {
					return 0, netip.AddrPort{}, err
				}
				return size, from.(*net.UDPAddr).AddrPort(), nil
			},
			Write: func(buf []byte, key netip.AddrPort, _ net.Conn) {
				if _, err := conn.WriteTo(buf, net.UDPAddrFromAddrPort(key)); err != nil {
					log.Debugf("gateway: 应答 guest %v: %v", key, err)
				}
			},
			Dial: func(from netip.AddrPort) (net.Conn, error) {
				peer, err := net.DialUDP("udp", nil, net.UDPAddrFromAddrPort(host))
				if err != nil {
					log.Warningf("gateway: 为 guest %v 打开到 %v 的 socket: %v", from, host, err)
					return nil, err
				}
				TuneUDPSocketBuffers(peer)
				return peer, nil
			},
			OnSend: func(err error) {
				log.Debugf("gateway: 发往 %v: %v", host, err)
			},
		})
		r.active.Go(forward.Serve)
	default:
		cancel()
		return nil, fmt.Errorf("gateway: 不支持转发 %q 网络", network)
	}
	return r, nil
}

// Close 停止监听并结束全部转发，等它们的 goroutine 退出。
func (r *Redirect) Close() {
	r.cancel()
	_ = r.listener.Close() // 唤醒 accept 或 serve。
	r.active.Wait()
}

type closerFunc func() error

func (f closerFunc) Close() error { return f() }

func (r *Redirect) acceptTCP(ctx context.Context, listener tcpip.Endpoint, queue *waiter.Queue, host netip.AddrPort) {
	entry, readable := waiter.NewChannelEntry(waiter.ReadableEvents)
	queue.EventRegister(&entry)
	defer queue.EventUnregister(&entry)
	for {
		endpoint, connQueue, err := listener.Accept(nil)
		if _, wait := err.(*tcpip.ErrWouldBlock); wait {
			select {
			case <-ctx.Done():
				return
			case <-readable:
			}
			continue
		}
		if err != nil {
			// 监听端点只在关闭时出错。
			return
		}
		guest := gonet.NewTCPConn(connQueue, endpoint)
		r.active.Go(func() { relayToHost(ctx, guest, endpoint, host) })
	}
}

func relayToHost(ctx context.Context, guest *gonet.TCPConn, endpoint tcpip.Endpoint, host netip.AddrPort) {
	var dialer net.Dialer
	conn, err := dialer.DialContext(ctx, "tcp", host.String())
	if err != nil {
		// guest 看到复位，与目的端口没有监听相同。
		endpoint.Abort()
		_ = guest.Close()
		log.Debugf("gateway: 转发到 %v: %v", host, err)
		return
	}
	if err := Relay(ctx, conn.(*net.TCPConn), guest, endpoint); err != nil {
		log.Debugf("gateway: 转发到 %v: %v", host, err)
	}
}
