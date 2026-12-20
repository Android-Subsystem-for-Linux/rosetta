//go:build linux || android

package boot

import (
	"fmt"
	"net/netip"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/netring"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// NetworkInterface is an Ethernet interface for the initial network
// namespace, parsed from its hosted message.
type NetworkInterface struct {
	Name      string
	MAC       tcpip.LinkAddress
	MTU       uint32
	Addresses []tcpip.ProtocolAddress
}

// ParseNetworkInterface checks an interface that a caller asks for.
func ParseNetworkInterface(config *hostedpb.NetworkInterface) (NetworkInterface, error) {
	iface := NetworkInterface{Name: config.GetName(), MAC: tcpip.LinkAddress(config.GetMac()), MTU: config.GetMtu()}
	if iface.Name == "" || len(iface.Name) >= unix.IFNAMSIZ {
		return iface, fmt.Errorf("boot: 网卡名 %q 无效", iface.Name)
	}
	if len(iface.MAC) != header.EthernetAddressSize || !header.IsValidUnicastEthernetAddress(iface.MAC) {
		return iface, fmt.Errorf("boot: 网卡 %s 的 MAC 地址 %x 不是单播地址", iface.Name, config.GetMac())
	}
	if iface.MTU < header.IPv4MinimumMTU {
		return iface, fmt.Errorf("boot: 网卡 %s 的 MTU %d 小于 %d", iface.Name, iface.MTU, header.IPv4MinimumMTU)
	}
	for _, raw := range config.GetAddresses() {
		prefix, err := netip.ParsePrefix(raw)
		if err != nil {
			return iface, fmt.Errorf("boot: 网卡 %s 的地址: %w", iface.Name, err)
		}
		iface.Addresses = append(iface.Addresses, tcpip.ProtocolAddress{
			Protocol:          protocolOf(prefix.Addr()),
			AddressWithPrefix: prefix,
		})
	}
	return iface, nil
}

// Route is a route of the initial network namespace, parsed from its hosted
// message.
type Route struct {
	Destination netip.Prefix
	Gateway     netip.Addr
	Interface   string
}

// ParseRoute checks a route that a caller asks for.
func ParseRoute(config *hostedpb.Route) (Route, error) {
	route := Route{Interface: config.GetInterface()}
	destination, err := netip.ParsePrefix(config.GetDestination())
	if err != nil {
		return route, fmt.Errorf("boot: 路由目的地址: %w", err)
	}
	destination = destination.Masked()
	route.Destination = destination
	if raw := config.GetGateway(); raw != "" {
		gateway, err := netip.ParseAddr(raw)
		if err != nil {
			return route, fmt.Errorf("boot: 路由 %s 的网关: %w", destination, err)
		}
		if gateway.Is4() != destination.Addr().Is4() {
			return route, fmt.Errorf("boot: 路由 %s 的网关 %s 属于另一个地址族", destination, gateway)
		}
		route.Gateway = gateway
	}
	return route, nil
}

func protocolOf(address netip.Addr) tcpip.NetworkProtocolNumber {
	if address.Is4() {
		return ipv4.ProtocolNumber
	}
	return ipv6.ProtocolNumber
}

// hostLink is an interface that AddNetworkInterface created on a netring from
// the caller.
type hostLink struct {
	nic      tcpip.NICID
	endpoint stack.LinkEndpoint
}

func (r *Runtime) rootStack() (*stack.Stack, error) {
	ns, ok := r.Kernel.RootNetworkNamespace().Stack().(*netstack.Stack)
	if !ok {
		return nil, fmt.Errorf("boot: host 网络模式不支持修改容器网络栈: %w", unix.EOPNOTSUPP)
	}
	return ns.Stack, nil
}

// AddNetworkInterface creates iface in the initial network namespace on fds,
// a sealed memfd netring and bidirectional eventfds, and routes the subnet of
// each address to it, as Linux does for a new address. The Runtime owns fds
// from the call.
func (r *Runtime) AddNetworkInterface(iface NetworkInterface, fds netring.RingFDs) error {
	owned := false
	defer func() {
		if !owned {
			netring.CloseFDs(fds)
		}
	}()
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	s, err := r.rootStack()
	if err != nil {
		return err
	}
	if _, ok := nicByName(s, iface.Name); ok {
		return fmt.Errorf("boot: 容器 %q 已有网卡 %s: %w", r.ID, iface.Name, unix.EEXIST)
	}
	endpoint, err := netring.NewEndpoint(netring.Options{
		FDs:         fds,
		Role:        netring.RolePeer,
		MTU:         iface.MTU,
		LinkAddress: iface.MAC,
		HostGSO:     true,
	})
	if err != nil {
		return fmt.Errorf("boot: 网卡 %s 的 netring: %w", iface.Name, err)
	}
	owned = true
	id := s.NextNICID()
	if err := s.CreateNICWithOptions(id, endpoint, stack.NICOptions{Name: iface.Name, DeliverLinkPackets: true}); err != nil {
		endpoint.Close()
		endpoint.Wait()
		return fmt.Errorf("boot: 创建网卡 %s: %v", iface.Name, err)
	}
	added := hostLink{nic: id, endpoint: endpoint}
	for _, address := range iface.Addresses {
		if err := s.AddProtocolAddress(id, address, stack.AddressProperties{}); err != nil {
			removeLink(s, added)
			return fmt.Errorf("boot: 网卡 %s 的地址 %s: %v", iface.Name, address.AddressWithPrefix, err)
		}
		s.AddRoute(tcpip.Route{Destination: address.AddressWithPrefix.Masked(), NIC: id})
	}
	if r.links == nil {
		r.links = make(map[string]hostLink)
	}
	r.links[iface.Name] = added
	return nil
}

// RemoveNetworkInterface removes an interface that AddNetworkInterface
// created, together with its routes, and closes its link.
func (r *Runtime) RemoveNetworkInterface(name string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() || r.Kernel == nil {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	link, ok := r.links[name]
	if !ok {
		return fmt.Errorf("boot: 容器 %q 没有加入的网卡 %s: %w", r.ID, name, unix.ENODEV)
	}
	s, err := r.rootStack()
	if err != nil {
		return err
	}
	delete(r.links, name)
	removeLink(s, link)
	return nil
}

// removeLink removes the NIC of link and waits until its netring endpoint
// finishes unmapping and closing its descriptors.
func removeLink(s *stack.Stack, link hostLink) {
	_ = s.RemoveNIC(link.nic) // Only fails for an unknown NIC, which the stack has already dropped.
	link.endpoint.Wait()
}

// removeLinksLocked removes every added interface when the Runtime closes.
func (r *Runtime) removeLinksLocked() {
	if len(r.links) == 0 {
		return
	}
	s, err := r.rootStack()
	if err != nil {
		return
	}
	for name, link := range r.links {
		removeLink(s, link)
		delete(r.links, name)
	}
}

// AddRoute adds a route of the initial network namespace. An identical route
// is an error, as for RTM_NEWROUTE with NLM_F_EXCL.
func (r *Runtime) AddRoute(route Route) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	s, err := r.rootStack()
	if err != nil {
		return err
	}
	entry, err := r.routeEntry(s, route)
	if err != nil {
		return err
	}
	for _, existing := range s.GetRouteTable() {
		if existing.Equal(entry) {
			return fmt.Errorf("boot: 容器 %q 已有路由 %s: %w", r.ID, describeRoute(route), unix.EEXIST)
		}
	}
	s.AddRoute(entry)
	return nil
}

// RemoveRoute removes a route that matches route exactly.
func (r *Runtime) RemoveRoute(route Route) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() || r.Kernel == nil {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	s, err := r.rootStack()
	if err != nil {
		return err
	}
	entry, err := r.routeEntry(s, route)
	if err != nil {
		return err
	}
	if s.RemoveRoutes(entry.Equal) == 0 {
		return fmt.Errorf("boot: 容器 %q 没有路由 %s: %w", r.ID, describeRoute(route), unix.ESRCH)
	}
	return nil
}

func (r *Runtime) routeEntry(s *stack.Stack, route Route) (tcpip.Route, error) {
	nic, ok := nicByName(s, route.Interface)
	if !ok {
		return tcpip.Route{}, fmt.Errorf("boot: 容器 %q 的路由 %s 指向不存在的网卡: %w", r.ID, describeRoute(route), unix.ENODEV)
	}
	return tcpip.Route{Destination: route.Destination, Gateway: route.Gateway, NIC: nic}, nil
}

func describeRoute(route Route) string {
	if route.Gateway.BitLen() == 0 {
		return fmt.Sprintf("%s dev %s", route.Destination, route.Interface)
	}
	return fmt.Sprintf("%s via %s dev %s", route.Destination, route.Gateway, route.Interface)
}

func nicByName(s *stack.Stack, name string) (tcpip.NICID, bool) {
	for id, info := range s.NICInfo() {
		if info.Name == name {
			return id, true
		}
	}
	return 0, false
}
