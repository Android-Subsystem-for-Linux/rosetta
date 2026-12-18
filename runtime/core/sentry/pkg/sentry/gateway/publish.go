//go:build linux || android

package gateway

import (
	"container/list"
	"context"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"sync"
	"time"

	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
)

// DefaultMaxUDPClients 是单个 UDPForwarder 允许同时保留的客户端映射上限。
const DefaultMaxUDPClients = 512

// publish 在 Android 上监听发布端口。guest 看到的客户端是网关地址
// 10.0.2.2 的临时端口，与 slirp4netns 及 Docker 的用户态代理相同；guest
// 服务须监听 eth0 地址或通配地址。
func (g *Gateway) publish(ports []Port) error {
	config := net.ListenConfig{KeepAlive: -1}
	for _, port := range ports {
		target := tcpip.FullAddress{NIC: gatewayNIC, Addr: ipv4Family.guest.Addr(), Port: port.Guest}
		switch port.Protocol {
		case "tcp":
			listener, err := config.Listen(g.ctx, "tcp", port.Host.String())
			if err != nil {
				return fmt.Errorf("gateway: 发布 %v: %w", port, err)
			}
			g.listeners = append(g.listeners, listener)
			if !g.spawn(func() { g.acceptTCP(listener, target) }) {
				return errClosing
			}
		case "udp":
			conn, err := config.ListenPacket(g.ctx, "udp", port.Host.String())
			if err != nil {
				return fmt.Errorf("gateway: 发布 %v: %w", port, err)
			}
			g.listeners = append(g.listeners, conn)
			udpConn := conn.(*net.UDPConn)
			TuneUDPSocketBuffers(udpConn)
			published := NewUDPForwarder(UDPForwarderConfig{
				Epoch: g.epoch,
				Spawn: g.spawn,
				ReadBatch: NewUDPBatchReader(udpConn, func(err error) {
					if !errors.Is(err, net.ErrClosed) {
						log.Warningf("gateway: 发布端口 %v 停止: %v", udpConn.LocalAddr(), err)
					}
				}),
				Write: func(buf []byte, key netip.AddrPort, _ net.Conn) {
					if _, err := udpConn.WriteToUDPAddrPort(buf, key); err != nil {
						log.Debugf("gateway: 应答 %v: %v", key, err)
					}
				},
				Dial: func(from netip.AddrPort) (net.Conn, error) {
					guest, err := gonet.DialUDP(g.stack, nil, &target, ipv4.ProtocolNumber)
					if err != nil {
						log.Warningf("gateway: 为 %v 创建到 guest %v:%d 的端点: %v", from, target.Addr, target.Port, err)
						return nil, err
					}
					return guest, nil
				},
				OnSend: func(err error) {
					log.Debugf("gateway: 发往 guest %v:%d: %v", target.Addr, target.Port, err)
				},
			})
			if !g.spawn(published.Serve) {
				return errClosing
			}
		default:
			return fmt.Errorf("gateway: 发布 %v: 未知协议", port)
		}
	}
	return nil
}

// ServeTCP 从 listener 持续接受连接并交给 onConn，直到 listener 关闭或 ctx 取消。
// 描述符耗尽等临时错误会指数退避重试，退避等待响应 ctx.Done()。
func ServeTCP(ctx context.Context, listener net.Listener, onConn func(net.Conn)) {
	var backoff time.Duration
	for {
		if ctx.Err() != nil {
			return
		}
		conn, err := listener.Accept()
		if errors.Is(err, net.ErrClosed) || ctx.Err() != nil {
			if conn != nil {
				_ = conn.Close()
			}
			return
		}
		if err != nil {
			// 描述符耗尽等错误会立即重现，像 net/http 那样退避重试。
			backoff = min(max(2*backoff, 5*time.Millisecond), time.Second)
			limitedLog.Warningf("gateway: 接受 %v 的连接: %v", listener.Addr(), err)
			timer := time.NewTimer(backoff)
			select {
			case <-ctx.Done():
				timer.Stop()
				return
			case <-timer.C:
			}
			continue
		}
		backoff = 0
		onConn(conn)
	}
}

func (g *Gateway) acceptTCP(listener net.Listener, target tcpip.FullAddress) {
	ServeTCP(g.ctx, listener, func(conn net.Conn) {
		host := conn.(*net.TCPConn)
		if !g.acquireSocket() {
			_ = host.SetLinger(0) // 拒绝：Close 发 RST。
			_ = host.Close()
			return
		}
		if !g.spawn(func() {
			defer g.releaseSocket()
			g.relayToGuest(host, target)
		}) {
			_ = host.Close() // 网关关闭，连接未读写。
			g.releaseSocket()
		}
	})
}

func (g *Gateway) relayToGuest(host *net.TCPConn, target tcpip.FullAddress) {
	guest, endpoint, err := DialTCP(g.ctx, g.stack, target)
	if err != nil {
		// guest 没有监听时客户端收到 RST，与端口未开放的主机相同。
		_ = host.SetLinger(0)
		_ = host.Close()
		log.Debugf("gateway: 连接 guest %v:%d: %v", target.Addr, target.Port, err)
		return
	}
	if err := Relay(g.ctx, host, guest, endpoint); err != nil {
		log.Debugf("gateway: 转发到 guest %v:%d: %v", target.Addr, target.Port, err)
	}
}

// UDPForwarderConfig 配置 UDPForwarder 的读写、建连与淘汰策略。
type UDPForwarderConfig struct {
	// Epoch 是单调时钟起点；零值时在构造处取当前时间。
	Epoch time.Time
	// MaxClients 限制并发客户端数；<= 0 时使用 DefaultMaxUDPClients。
	MaxClients int
	// IdleTimeout > 0 时按固定空闲时长老化；否则按 Linux conntrack 规则老化。
	IdleTimeout time.Duration
	// Spawn 启动应答转发 goroutine；返回 false 表示正在关闭。为空时直接 go fn()。
	Spawn func(func()) bool
	// Read 从监听侧读取一个数据报，返回字节数、来源地址与错误（未提供 ReadBatch 时使用）。
	Read func([]byte) (int, netip.AddrPort, error)
	// ReadBatch 批量读取监听侧数据报（如 recvmmsg），优先于 Read。
	ReadBatch func(deliver func(UDPPacket)) error
	// Write 将对端应答发回来源地址，同时传入对应的 peer 连接供携带每连接元数据。
	Write func(buf []byte, key netip.AddrPort, peer net.Conn)
	// Dial 为新来源建立对端连接；在 Serve 的同一 goroutine 中调用。
	Dial func(netip.AddrPort) (net.Conn, error)
	// OnSend 在写入对端失败时调用，可为空。
	OnSend func(error)
}

// UDPForwarder 在监听端与对端之间按来源地址建立 1:1 连接，并结合硬上限
// LRU 淘汰与空闲老化回收映射，供发布端口、转发规则与引擎代理共用。
type UDPForwarder struct {
	epoch       time.Time
	maxClients  int
	idleTimeout time.Duration
	spawn       func(func()) bool
	read        func([]byte) (int, netip.AddrPort, error)
	readBatch   func(func(UDPPacket)) error
	write       func([]byte, netip.AddrPort, net.Conn)
	dial        func(netip.AddrPort) (net.Conn, error)
	onSend      func(error)

	mu      sync.Mutex
	closed  bool
	clients map[netip.AddrPort]*list.Element
	order   list.List
}

type udpForwardClient struct {
	key  netip.AddrPort
	peer net.Conn
	age  flowAge
}

// NewUDPForwarder 创建一个有界 LRU UDPForwarder。
func NewUDPForwarder(cfg UDPForwarderConfig) *UDPForwarder {
	epoch := cfg.Epoch
	if epoch.IsZero() {
		epoch = time.Now()
	}
	maxClients := cfg.MaxClients
	if maxClients <= 0 {
		maxClients = DefaultMaxUDPClients
	}
	spawn := cfg.Spawn
	if spawn == nil {
		spawn = func(fn func()) bool { go fn(); return true }
	}
	return &UDPForwarder{
		epoch:       epoch,
		maxClients:  maxClients,
		idleTimeout: cfg.IdleTimeout,
		spawn:       spawn,
		read:        cfg.Read,
		readBatch:   cfg.ReadBatch,
		write:       cfg.Write,
		dial:        cfg.Dial,
		onSend:      cfg.OnSend,
		clients:     make(map[netip.AddrPort]*list.Element),
	}
}

func (u *UDPForwarder) now() time.Duration {
	return time.Since(u.epoch)
}

func (u *UDPForwarder) expiry(client *udpForwardClient) time.Duration {
	if u.idleTimeout > 0 {
		return time.Duration(client.age.active.Load()) + u.idleTimeout
	}
	return client.age.expiry(true)
}

// Serve 持续读取并转发数据报，直到 Read/ReadBatch 返回错误；退出时关闭全部活跃客户端映射。
func (u *UDPForwarder) Serve() {
	defer u.closeAll()
	if u.readBatch != nil {
		for {
			if err := u.readBatch(u.forward); err != nil {
				return
			}
		}
	}
	buf := make([]byte, maxDatagram)
	for {
		size, from, err := u.read(buf)
		if err != nil {
			return
		}
		u.forward(UDPPacket{Payload: buf[:size], From: from})
	}
}

func (u *UDPForwarder) forward(pkt UDPPacket) {
	client := u.client(pkt.From)
	if client == nil {
		return
	}
	client.age.touch(u.now())
	if _, err := client.peer.Write(pkt.Payload); err != nil && u.onSend != nil {
		u.onSend(err)
	}
}

func (u *UDPForwarder) client(from netip.AddrPort) *udpForwardClient {
	u.mu.Lock()
	if elem := u.clients[from]; elem != nil {
		u.order.MoveToFront(elem)
		client := elem.Value.(*udpForwardClient)
		u.mu.Unlock()
		return client
	}
	u.mu.Unlock()

	peer, err := u.dial(from)
	if err != nil {
		return nil
	}
	client := &udpForwardClient{key: from, peer: peer}
	client.age.touch(u.now())

	var evicted *udpForwardClient
	u.mu.Lock()
	if u.closed {
		u.mu.Unlock()
		_ = peer.Close()
		return nil
	}
	if len(u.clients) >= u.maxClients {
		if oldest := u.order.Back(); oldest != nil {
			evicted = oldest.Value.(*udpForwardClient)
			u.order.Remove(oldest)
			delete(u.clients, evicted.key)
		}
	}
	elem := u.order.PushFront(client)
	u.clients[from] = elem
	if !u.spawn(func() { u.reply(client) }) {
		u.order.Remove(elem)
		delete(u.clients, from)
		u.mu.Unlock()
		_ = peer.Close() // 关闭中，端点未使用。
		if evicted != nil {
			_ = evicted.peer.Close()
		}
		return nil
	}
	u.mu.Unlock()
	if evicted != nil {
		_ = evicted.peer.Close() // 唤醒并结束被淘汰客户端的 reply goroutine。
	}
	return client
}

// reply 把对端应答发回来源地址，并在映射老化后删除客户端。
func (u *UDPForwarder) reply(client *udpForwardClient) {
	defer u.remove(client)
	buf := make([]byte, maxDatagram)
	for {
		if client.peer.SetReadDeadline(u.epoch.Add(u.expiry(client))) != nil {
			return
		}
		size, err := client.peer.Read(buf)
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			if u.now() >= u.expiry(client) {
				return
			}
			continue
		}
		if err != nil {
			return
		}
		client.age.reply(u.now())
		u.write(buf[:size], client.key, client.peer)
	}
}

func (u *UDPForwarder) remove(client *udpForwardClient) {
	u.mu.Lock()
	if elem := u.clients[client.key]; elem != nil && elem.Value.(*udpForwardClient) == client {
		delete(u.clients, client.key)
		u.order.Remove(elem)
	}
	u.mu.Unlock()
	_ = client.peer.Close() // 唤醒或结束 reply；端点没有待发数据。
}

func (u *UDPForwarder) closeAll() {
	u.mu.Lock()
	u.closed = true
	peers := make([]net.Conn, 0, len(u.clients))
	for address, elem := range u.clients {
		delete(u.clients, address)
		u.order.Remove(elem)
		peers = append(peers, elem.Value.(*udpForwardClient).peer)
	}
	u.mu.Unlock()
	for _, peer := range peers {
		_ = peer.Close() // 唤醒 reply。
	}
}
