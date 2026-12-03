//go:build linux || android

package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/netip"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/link/ethernet"
	"gvisor.dev/gvisor/pkg/tcpip/link/nested"
	"gvisor.dev/gvisor/pkg/tcpip/link/veth"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/icmp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

// family 是一个地址族在 eth0 上的地址，沿用 slirp4netns 的约定。
type family struct {
	protocol tcpip.NetworkProtocolNumber
	guest    tcpip.AddressWithPrefix
	router   tcpip.Address
	dns      tcpip.Address
	anywhere tcpip.Subnet
}

var (
	ipv4Family = family{
		protocol: ipv4.ProtocolNumber,
		guest:    tcpip.AddressWithPrefix{Address: tcpip.AddrFrom4([4]byte{10, 0, 2, 100}), PrefixLen: 24},
		router:   tcpip.AddrFrom4([4]byte{10, 0, 2, 2}),
		dns:      tcpip.AddrFrom4([4]byte{10, 0, 2, 3}),
		anywhere: header.IPv4EmptySubnet,
	}
	ipv6Family = family{
		protocol: ipv6.ProtocolNumber,
		guest:    tcpip.AddressWithPrefix{Address: tcpip.AddrFrom16(netip.MustParseAddr("fd00::100").As16()), PrefixLen: 64},
		router:   tcpip.AddrFrom16(netip.MustParseAddr("fd00::2").As16()),
		dns:      tcpip.AddrFrom16(netip.MustParseAddr("fd00::3").As16()),
		anywhere: header.IPv6EmptySubnet,
	}
	families = [...]*family{&ipv4Family, &ipv6Family}
)

// familyOf 返回 address 所属的地址族。
func familyOf(address tcpip.Address) *family {
	if address.Len() == header.IPv6AddressSize {
		return &ipv6Family
	}
	return &ipv4Family
}

const (
	gatewayNIC tcpip.NICID = 1
	// eth0 的网络层 MTU 与 Linux、gVisor 的 veth 相同。TCP 以 GSO 包穿过
	// veth，吞吐不受它限制；UDP 应用按它选择报文大小。
	mtu        = 1500
	defaultTTL = 64
)

// limitedLog 记录 guest 流量能够反复触发的告警。
var limitedLog = log.BasicRateLimitedLogger(time.Minute)

// Gateway 是一个容器的 NAT 网关：同进程内的独立 netstack 经 veth 连到
// guest 的 eth0，混杂模式接收发往任意地址的包，并以对端地址回包。
type Gateway struct {
	stack *stack.Stack
	ctx   context.Context
	stop  context.CancelFunc
	epoch time.Time

	mu      sync.Mutex
	closing bool
	tasks   sync.WaitGroup

	// sockets 统计网关持有的 Android socket。上限为 Sentry 描述符软限制的
	// 一半，guest 流量不能耗尽 Sentry 自己的文件描述符。
	sockets    atomic.Int64
	maxSockets int64

	tcp       tcpNAT
	udp       datagramNAT
	ping      datagramNAT
	dnsSlots  chan struct{}
	listeners []io.Closer
}

// Attach 在 guest 中创建 eth0，经新建的网关出网并打开发布端口。
// Close 释放网关，guest 中的 eth0 随之移除。
func Attach(guest *stack.Stack, ports []Port) (*Gateway, error) {
	var limit unix.Rlimit
	if err := unix.Getrlimit(unix.RLIMIT_NOFILE, &limit); err != nil {
		return nil, fmt.Errorf("gateway: 读取描述符限制: %w", err)
	}
	g := &Gateway{
		stack: stack.New(stack.Options{
			NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
			TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6},
			// 网关栈不进入 checkpoint，它关闭的端点不能留在随内核保存的
			// 全局 dangling 集合里。
			ExcludeFromSave: true,
		}),
		epoch:      time.Now(),
		maxSockets: int64(limit.Cur / 2),
		dnsSlots:   make(chan struct{}, dnsConcurrency),
	}
	g.ctx, g.stop = context.WithCancel(context.Background())
	g.tcp.init(g)
	g.udp.init(g, true, g.deliverUDP)
	g.ping.init(g, false, g.deliverEchoReply)

	guestLink, gatewayLink := veth.NewPair(mtu, veth.DefaultBacklogSize)
	if err := g.stack.CreateNICWithOptions(gatewayNIC, ethernet.NewWithNetworkMTU(gatewayLink), stack.NICOptions{Name: "gateway"}); err != nil {
		gatewayLink.Close()
		g.stack.Destroy()
		return nil, fmt.Errorf("gateway: 创建网关网卡: %v", err)
	}
	// 此后 veth 归网关栈所有，Close 一并关闭两端。
	if err := g.configure(); err != nil {
		g.Close()
		return nil, err
	}
	if err := g.publish(ports); err != nil {
		g.Close()
		return nil, err
	}
	if err := attachGuest(guest, newExternalLink(guestLink)); err != nil {
		g.Close()
		return nil, err
	}
	return g, nil
}

func (g *Gateway) configure() error {
	s := g.stack
	if err := s.SetPromiscuousMode(gatewayNIC, true); err != nil {
		return fmt.Errorf("gateway: 混杂模式: %v", err)
	}
	if err := s.SetSpoofing(gatewayNIC, true); err != nil {
		return fmt.Errorf("gateway: 源地址伪装: %v", err)
	}
	var routes []tcpip.Route
	for _, f := range families {
		router := tcpip.ProtocolAddress{Protocol: f.protocol, AddressWithPrefix: tcpip.AddressWithPrefix{Address: f.router, PrefixLen: f.guest.PrefixLen}}
		if err := s.AddProtocolAddress(gatewayNIC, router, stack.AddressProperties{}); err != nil {
			return fmt.Errorf("gateway: 地址 %v: %v", router.AddressWithPrefix, err)
		}
		// DNS 地址只用于应答，网关主动连接 guest 时以路由器地址为源。
		dns := tcpip.ProtocolAddress{Protocol: f.protocol, AddressWithPrefix: f.dns.WithPrefix()}
		if err := s.AddProtocolAddress(gatewayNIC, dns, stack.AddressProperties{PEB: stack.NeverPrimaryEndpoint}); err != nil {
			return fmt.Errorf("gateway: 地址 %v: %v", dns.AddressWithPrefix, err)
		}
		routes = append(routes, tcpip.Route{Destination: f.guest.Subnet(), NIC: gatewayNIC})
	}
	s.SetRouteTable(routes)
	s.SetTransportProtocolHandler(tcp.ProtocolNumber, g.tcp.handle)
	s.SetTransportProtocolHandler(udp.ProtocolNumber, g.handleUDP)
	s.SetTransportProtocolHandler(icmp.ProtocolNumber4, g.handleEcho)
	s.SetTransportProtocolHandler(icmp.ProtocolNumber6, g.handleEcho)
	return g.serveDNS()
}

func attachGuest(guest *stack.Stack, link stack.LinkEndpoint) error {
	nic := guest.NextNICID()
	if err := guest.CreateNICWithOptions(nic, ethernet.NewWithNetworkMTU(link), stack.NICOptions{Name: "eth0", DeliverLinkPackets: true}); err != nil {
		link.Close()
		return fmt.Errorf("gateway: 创建 eth0: %v", err)
	}
	for _, f := range families {
		address := tcpip.ProtocolAddress{Protocol: f.protocol, AddressWithPrefix: f.guest}
		if err := guest.AddProtocolAddress(nic, address, stack.AddressProperties{}); err != nil {
			return fmt.Errorf("gateway: eth0 地址 %v: %v", address.AddressWithPrefix, err)
		}
		guest.AddRoute(tcpip.Route{Destination: f.guest.Subnet(), NIC: nic})
		guest.AddRoute(tcpip.Route{Destination: f.anywhere, Gateway: f.router, NIC: nic})
	}
	return nil
}

// externalLink 是 eth0 的 guest 端。对端网关不进入 checkpoint，因此去掉
// veth 的保存能力：经 eth0 的连接在恢复时终止，与上游的 fdbased 网卡一致。
type externalLink struct {
	nested.Endpoint
}

func newExternalLink(child stack.LinkEndpoint) *externalLink {
	link := new(externalLink)
	link.Init(child, link)
	return link
}

// Capabilities implements stack.LinkEndpoint.Capabilities.
func (l *externalLink) Capabilities() stack.LinkEndpointCapabilities {
	return l.Endpoint.Capabilities() &^ stack.CapabilitySaveRestore
}

// Close 关闭发布端口与全部 Android socket，等待网关的 goroutine 退出后
// 销毁网关栈。返回时 guest 的 eth0 已移除。
func (g *Gateway) Close() {
	g.mu.Lock()
	g.closing = true
	g.mu.Unlock()
	g.stop()
	for _, listener := range g.listeners {
		_ = listener.Close() // 只为唤醒 Accept/Read，关闭错误不影响回收。
	}
	g.udp.closeAll()
	g.ping.closeAll()
	// 中止网关栈的全部端点，唤醒阻塞在 guest 侧读写上的 goroutine。
	g.stack.Close()
	g.tasks.Wait()
	g.stack.Wait()
}

// spawn 在 Close 等待的 goroutine 上运行 f；网关关闭后返回 false。
func (g *Gateway) spawn(f func()) bool {
	if !g.acquire() {
		return false
	}
	go func() {
		defer g.tasks.Done()
		f()
	}()
	return true
}

func (g *Gateway) acquire() bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.closing {
		return false
	}
	g.tasks.Add(1)
	return true
}

func (g *Gateway) acquireSocket() bool {
	if g.sockets.Add(1) > g.maxSockets {
		g.sockets.Add(-1)
		limitedLog.Warningf("gateway: Android socket 已达上限 %d，丢弃新的连接", g.maxSockets)
		return false
	}
	return true
}

func (g *Gateway) releaseSocket() {
	g.sockets.Add(-1)
}

// now 返回网关的单调时钟。
func (g *Gateway) now() time.Duration {
	return time.Since(g.epoch)
}

// destination 是网关对一个目的地址的处理方式。
type destination int

const (
	// external 经 Android socket 转发。
	external destination = iota
	// local 是网关自己的地址，由网关栈按普通主机应答。
	local
	// unroutable 像路由器丢弃不可转发的地址那样静默丢弃。
	unroutable
)

func classify(address tcpip.Address) destination {
	f := familyOf(address)
	subnet := f.guest.Subnet()
	switch {
	case address == f.router || address == f.dns:
		return local
	case subnet.Contains(address):
		return unroutable
	}
	if f == &ipv6Family {
		// 未指定、回环、链路本地、组播与 IPv4 映射地址不出本地网络。
		if address == header.IPv6Any || header.IsV6LoopbackAddress(address) || header.IsV6LinkLocalUnicastAddress(address) ||
			header.IsV6MulticastAddress(address) || header.IsV4MappedAddress(address) {
			return unroutable
		}
		return external
	}
	// 0/8、127/8、169.254/16、组播与保留段（含受限广播）不出本地网络。
	b := address.As4()
	if b[0] == 0 || b[0] == 127 || b[0] >= 224 || (b[0] == 169 && b[1] == 254) {
		return unroutable
	}
	return external
}

func addrPort(address tcpip.Address, port uint16) netip.AddrPort {
	ip, _ := netip.AddrFromSlice(address.AsSlice())
	return netip.AddrPortFrom(ip, port)
}

// unreachable 是路由器为 Android socket 的错误回给 guest 的 ICMP 不可达原因。
type unreachable int

const (
	networkUnreachable unreachable = iota
	hostUnreachable
	prohibited
)

func unreachableReason(err error) (unreachable, bool) {
	switch {
	case errors.Is(err, unix.ENETUNREACH), errors.Is(err, unix.ENETDOWN):
		return networkUnreachable, true
	case errors.Is(err, unix.EHOSTUNREACH), errors.Is(err, unix.EHOSTDOWN):
		return hostUnreachable, true
	case errors.Is(err, unix.EACCES), errors.Is(err, unix.EPERM):
		return prohibited, true
	}
	return 0, false
}
