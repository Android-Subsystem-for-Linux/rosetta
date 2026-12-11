//go:build linux || android

package gateway

import (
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
			if !g.spawn(func() { g.acceptTCP(listener.(*net.TCPListener), target) }) {
				return errClosing
			}
		case "udp":
			conn, err := config.ListenPacket(g.ctx, "udp", port.Host.String())
			if err != nil {
				return fmt.Errorf("gateway: 发布 %v: %w", port, err)
			}
			g.listeners = append(g.listeners, conn)
			udpConn := conn.(*net.UDPConn)
			published := newUDPForwarder(
				g.epoch,
				g.now,
				g.spawn,
				func(buf []byte) (int, netip.AddrPort, error) {
					size, from, err := udpConn.ReadFromUDPAddrPort(buf)
					if err != nil && !errors.Is(err, net.ErrClosed) {
						log.Warningf("gateway: 发布端口 %v 停止: %v", udpConn.LocalAddr(), err)
					}
					return size, from, err
				},
				func(buf []byte, key netip.AddrPort) {
					if _, err := udpConn.WriteToUDPAddrPort(buf, key); err != nil {
						log.Debugf("gateway: 应答 %v: %v", key, err)
					}
				},
				func(from netip.AddrPort) (net.Conn, error) {
					guest, err := gonet.DialUDP(g.stack, nil, &target, ipv4.ProtocolNumber)
					if err != nil {
						log.Warningf("gateway: 为 %v 创建到 guest %v:%d 的端点: %v", from, target.Addr, target.Port, err)
						return nil, err
					}
					return guest, nil
				},
				func(err error) {
					log.Debugf("gateway: 发往 guest %v:%d: %v", target.Addr, target.Port, err)
				},
			)
			if !g.spawn(published.serve) {
				return errClosing
			}
		default:
			return fmt.Errorf("gateway: 发布 %v: 未知协议", port)
		}
	}
	return nil
}

func (g *Gateway) acceptTCP(listener *net.TCPListener, target tcpip.FullAddress) {
	var backoff time.Duration
	for {
		host, err := listener.AcceptTCP()
		if errors.Is(err, net.ErrClosed) {
			return
		}
		if err != nil {
			// 描述符耗尽等错误会立即重现，像 net/http 那样退避重试。
			backoff = min(max(2*backoff, 5*time.Millisecond), time.Second)
			limitedLog.Warningf("gateway: 接受 %v 的连接: %v", listener.Addr(), err)
			time.Sleep(backoff)
			continue
		}
		backoff = 0
		if !g.acquireSocket() {
			_ = host.SetLinger(0) // 拒绝：Close 发 RST。
			_ = host.Close()
			continue
		}
		if !g.spawn(func() {
			defer g.releaseSocket()
			g.relayToGuest(host, target)
		}) {
			_ = host.Close() // 网关关闭，连接未读写。
			g.releaseSocket()
			return
		}
	}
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

// udpForwarder 在监听端与对端之间按来源地址建立 1:1 连接并按流老化回收，
// 供发布端口（Android → guest）与转发规则（guest → Android）共用。
type udpForwarder struct {
	epoch  time.Time
	now    func() time.Duration
	spawn  func(func()) bool
	read   func([]byte) (int, netip.AddrPort, error)
	write  func([]byte, netip.AddrPort)
	dial   func(netip.AddrPort) (net.Conn, error)
	onSend func(error)

	mu      sync.Mutex
	clients map[netip.AddrPort]*udpForwardClient
}

type udpForwardClient struct {
	key  netip.AddrPort
	peer net.Conn
	age  flowAge
}

func newUDPForwarder(
	epoch time.Time,
	now func() time.Duration,
	spawn func(func()) bool,
	read func([]byte) (int, netip.AddrPort, error),
	write func([]byte, netip.AddrPort),
	dial func(netip.AddrPort) (net.Conn, error),
	onSend func(error),
) *udpForwarder {
	return &udpForwarder{
		epoch:   epoch,
		now:     now,
		spawn:   spawn,
		read:    read,
		write:   write,
		dial:    dial,
		onSend:  onSend,
		clients: make(map[netip.AddrPort]*udpForwardClient),
	}
}

func (u *udpForwarder) serve() {
	defer u.closeAll()
	buf := make([]byte, maxDatagram)
	for {
		size, from, err := u.read(buf)
		if err != nil {
			return
		}
		client := u.client(from)
		if client == nil {
			continue
		}
		client.age.touch(u.now())
		if _, err := client.peer.Write(buf[:size]); err != nil {
			u.onSend(err)
		}
	}
}

func (u *udpForwarder) client(from netip.AddrPort) *udpForwardClient {
	u.mu.Lock()
	defer u.mu.Unlock()
	if client := u.clients[from]; client != nil {
		return client
	}
	peer, err := u.dial(from)
	if err != nil {
		return nil
	}
	client := &udpForwardClient{key: from, peer: peer}
	client.age.touch(u.now())
	if !u.spawn(func() { u.reply(client) }) {
		_ = peer.Close() // 网关关闭，端点未使用。
		return nil
	}
	u.clients[from] = client
	return client
}

// reply 把对端应答发回来源地址，并在映射老化后删除客户端。
func (u *udpForwarder) reply(client *udpForwardClient) {
	defer u.remove(client)
	buf := make([]byte, maxDatagram)
	for {
		if client.peer.SetReadDeadline(u.epoch.Add(client.age.expiry(true))) != nil {
			return
		}
		size, err := client.peer.Read(buf)
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			if u.now() >= client.age.expiry(true) {
				return
			}
			continue
		}
		if err != nil {
			return
		}
		client.age.reply(u.now())
		u.write(buf[:size], client.key)
	}
}

func (u *udpForwarder) remove(client *udpForwardClient) {
	u.mu.Lock()
	if u.clients[client.key] == client {
		delete(u.clients, client.key)
	}
	u.mu.Unlock()
	_ = client.peer.Close() // 唤醒或结束 reply；端点没有待发数据。
}

func (u *udpForwarder) closeAll() {
	u.mu.Lock()
	defer u.mu.Unlock()
	for address, client := range u.clients {
		delete(u.clients, address)
		_ = client.peer.Close() // 唤醒 reply。
	}
}
