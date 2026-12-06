//go:build linux || android

package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/netip"
	"os"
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
		forward := &udpRedirect{redirect: r, conn: conn, host: host, epoch: time.Now(), clients: make(map[netip.AddrPort]*udpRedirectClient)}
		r.active.Go(forward.serve)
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

// udpRedirect 是 UDP 的转发：guest 的每个来源地址一个连到 host 的 Android
// socket，应答以原目的地址为源发回 guest。
type udpRedirect struct {
	redirect *Redirect
	conn     *gonet.UDPConn
	host     netip.AddrPort
	epoch    time.Time

	mu      sync.Mutex
	clients map[netip.AddrPort]*udpRedirectClient
}

type udpRedirectClient struct {
	address *net.UDPAddr
	conn    *net.UDPConn
	age     flowAge
}

func (u *udpRedirect) now() time.Duration {
	return time.Since(u.epoch)
}

func (u *udpRedirect) serve() {
	defer u.closeAll()
	buf := make([]byte, maxDatagram)
	for {
		size, from, err := u.conn.ReadFrom(buf)
		if err != nil {
			// 未连接的端点只在关闭时出错。
			return
		}
		client := u.client(from.(*net.UDPAddr))
		if client == nil {
			continue
		}
		client.age.touch(u.now())
		if _, err := client.conn.Write(buf[:size]); err != nil {
			log.Debugf("gateway: 发往 %v: %v", u.host, err)
		}
	}
}

func (u *udpRedirect) client(from *net.UDPAddr) *udpRedirectClient {
	key := from.AddrPort()
	u.mu.Lock()
	defer u.mu.Unlock()
	if client := u.clients[key]; client != nil {
		return client
	}
	conn, err := net.DialUDP("udp", nil, net.UDPAddrFromAddrPort(u.host))
	if err != nil {
		log.Warningf("gateway: 为 guest %v 打开到 %v 的 socket: %v", from, u.host, err)
		return nil
	}
	client := &udpRedirectClient{address: from, conn: conn}
	client.age.touch(u.now())
	u.clients[key] = client
	u.redirect.active.Go(func() { u.reply(client) })
	return client
}

// reply 把 host 的应答发回 guest，并在流老化后删除客户端。
func (u *udpRedirect) reply(client *udpRedirectClient) {
	defer u.remove(client)
	buf := make([]byte, maxDatagram)
	for {
		if client.conn.SetReadDeadline(u.epoch.Add(client.age.expiry(true))) != nil {
			return
		}
		size, err := client.conn.Read(buf)
		if errors.Is(err, os.ErrDeadlineExceeded) {
			if u.now() >= client.age.expiry(true) {
				return
			}
			continue
		}
		if err != nil {
			return
		}
		client.age.reply(u.now())
		if _, err := u.conn.WriteTo(buf[:size], client.address); err != nil {
			log.Debugf("gateway: 应答 guest %v: %v", client.address, err)
		}
	}
}

func (u *udpRedirect) remove(client *udpRedirectClient) {
	u.mu.Lock()
	if u.clients[client.address.AddrPort()] == client {
		delete(u.clients, client.address.AddrPort())
	}
	u.mu.Unlock()
	_ = client.conn.Close() // 结束或唤醒 reply。
}

func (u *udpRedirect) closeAll() {
	u.mu.Lock()
	defer u.mu.Unlock()
	for key, client := range u.clients {
		delete(u.clients, key)
		_ = client.conn.Close() // 唤醒 reply。
	}
}
