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
		target := tcpip.FullAddress{NIC: gatewayNIC, Addr: ipv4Family.guest.Address, Port: port.Guest}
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
			published := &udpPort{g: g, conn: conn.(*net.UDPConn), target: target, clients: make(map[netip.AddrPort]*udpClient)}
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

// udpPort 是一个发布的 UDP 端口：每个 Android 客户端对应网关栈上一个
// 连到 guest 服务的 UDP 端点，老化规则与 NAT 映射相同。
type udpPort struct {
	g      *Gateway
	conn   *net.UDPConn
	target tcpip.FullAddress

	mu      sync.Mutex
	clients map[netip.AddrPort]*udpClient
}

type udpClient struct {
	address netip.AddrPort
	guest   *gonet.UDPConn
	age     flowAge
}

func (u *udpPort) serve() {
	defer u.closeAll()
	buf := make([]byte, maxDatagram)
	for {
		size, from, err := u.conn.ReadFromUDPAddrPort(buf)
		if err != nil {
			// 未连接的 UDP socket 只在关闭时出错。
			if !errors.Is(err, net.ErrClosed) {
				log.Warningf("gateway: 发布端口 %v 停止: %v", u.conn.LocalAddr(), err)
			}
			return
		}
		client := u.client(from)
		if client == nil {
			continue
		}
		client.age.touch(u.g.now())
		if _, err := client.guest.Write(buf[:size]); err != nil {
			log.Debugf("gateway: 发往 guest %v:%d: %v", u.target.Addr, u.target.Port, err)
		}
	}
}

func (u *udpPort) client(from netip.AddrPort) *udpClient {
	u.mu.Lock()
	defer u.mu.Unlock()
	if client := u.clients[from]; client != nil {
		return client
	}
	guest, err := gonet.DialUDP(u.g.stack, nil, &u.target, ipv4.ProtocolNumber)
	if err != nil {
		log.Warningf("gateway: 为 %v 创建到 guest %v:%d 的端点: %v", from, u.target.Addr, u.target.Port, err)
		return nil
	}
	client := &udpClient{address: from, guest: guest}
	client.age.touch(u.g.now())
	if !u.g.spawn(func() { u.reply(client) }) {
		_ = guest.Close() // 网关关闭，端点未使用。
		return nil
	}
	u.clients[from] = client
	return client
}

// reply 把 guest 服务的应答发回客户端，并在映射老化后删除客户端。
func (u *udpPort) reply(client *udpClient) {
	defer u.remove(client)
	buf := make([]byte, maxDatagram)
	for {
		if client.guest.SetReadDeadline(u.g.epoch.Add(client.age.expiry(true))) != nil {
			return
		}
		size, err := client.guest.Read(buf)
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			if u.g.now() >= client.age.expiry(true) {
				return
			}
			continue
		}
		if err != nil {
			return
		}
		client.age.reply(u.g.now())
		if _, err := u.conn.WriteToUDPAddrPort(buf[:size], client.address); err != nil {
			log.Debugf("gateway: 应答 %v: %v", client.address, err)
		}
	}
}

func (u *udpPort) remove(client *udpClient) {
	u.mu.Lock()
	if u.clients[client.address] == client {
		delete(u.clients, client.address)
	}
	u.mu.Unlock()
	_ = client.guest.Close() // 唤醒或结束 reply；端点没有待发数据。
}

func (u *udpPort) closeAll() {
	u.mu.Lock()
	defer u.mu.Unlock()
	for address, client := range u.clients {
		delete(u.clients, address)
		_ = client.guest.Close() // 唤醒 reply。
	}
}
