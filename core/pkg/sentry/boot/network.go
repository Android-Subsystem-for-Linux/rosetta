//go:build linux || android

package boot

import (
	"fmt"
	"sync/atomic"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/socket/netfilter"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/link/channel"
	"gvisor.dev/gvisor/pkg/tcpip/link/ethernet"
	"gvisor.dev/gvisor/pkg/tcpip/link/loopback"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/icmp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/raw"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

var networkSequence atomic.Uint64

func newNetworkStack(allowPacketWrite bool, extraNICs int) (*netstack.Stack, error) {
	stackImpl := stack.New(stack.Options{
		NetworkProtocols: []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{
			tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6,
		},
		Clock: tcpip.NewStdClock(), Stats: netstack.Metrics,
		HandleLocal: true, RawFactory: raw.EndpointFactory{},
		AllowPacketEndpointWrite: allowPacketWrite,
		DefaultIPTables:          netfilter.DefaultLinuxTables,
	})
	net := netstack.NewStack(stackImpl, networkSequence.Add(1))
	if err := (networkConfig{extraNICs: extraNICs}).configureLinks(stackImpl); err != nil {
		net.Destroy()
		return nil, err
	}
	return net, nil
}

// networkConfig describes the root namespace links. Restore discards saved
// NICs (stack.ResetConfig) and recreates them through ConfigureNetwork.
type networkConfig struct{ extraNICs int }

// ConfigureNetwork implements inet.NetworkArgs.ConfigureNetwork.
func (c networkConfig) ConfigureNetwork(s inet.Stack) error {
	net, ok := s.(*netstack.Stack)
	if !ok {
		return fmt.Errorf("boot: 恢复的网络栈类型 %T 不是 netstack", s)
	}
	return c.configureLinks(net.Stack)
}

func (c networkConfig) configureLinks(stackImpl *stack.Stack) error {
	nic := stackImpl.NextNICID()
	if nic != linux.LOOPBACK_IFINDEX {
		return fmt.Errorf("boot: loopback NIC 编号 %d", nic)
	}
	if err := stackImpl.CreateNICWithOptions(nic, ethernet.New(loopback.New()), stack.NICOptions{
		Name: "lo", DeliverLinkPackets: true,
	}); err != nil {
		return fmt.Errorf("boot: 创建 loopback: %v", err)
	}
	addresses := []tcpip.ProtocolAddress{
		{Protocol: ipv4.ProtocolNumber, AddressWithPrefix: tcpip.AddressWithPrefix{
			Address: tcpip.AddrFrom4([4]byte{127, 0, 0, 1}), PrefixLen: 8,
		}},
		{Protocol: ipv6.ProtocolNumber, AddressWithPrefix: tcpip.AddressWithPrefix{
			Address: tcpip.AddrFrom16([16]byte{15: 1}), PrefixLen: 128,
		}},
	}
	for _, address := range addresses {
		if err := stackImpl.AddProtocolAddress(nic, address, stack.AddressProperties{}); err != nil {
			return fmt.Errorf("boot: loopback 地址: %v", err)
		}
	}
	var routes []tcpip.Route
	for _, address := range addresses {
		subnet := address.AddressWithPrefix.Subnet()
		routes = append(routes, tcpip.Route{Destination: subnet, NIC: nic})
	}
	stackImpl.SetRouteTable(routes)
	for index := 0; index < c.extraNICs; index++ {
		id := stackImpl.NextNICID()
		address := tcpip.LinkAddress([]byte{0x02, 0, byte(id >> 24), byte(id >> 16), byte(id >> 8), byte(id)})
		endpoint := ethernet.New(channel.New(0, 1514, address))
		if err := stackImpl.CreateNICWithOptions(id, endpoint, stack.NICOptions{Name: fmt.Sprintf("eth%d", index)}); err != nil {
			endpoint.Close()
			return fmt.Errorf("boot: 创建 eth%d: %v", index, err)
		}
	}
	return nil
}

// networkFactory creates the stacks of guest-created network namespaces.
//
// +stateify savable
type networkFactory struct{ allowPacketWrite bool }

// CreateStack implements inet.NetworkStackCreator.CreateStack.
func (f *networkFactory) CreateStack() (inet.Stack, error) {
	return newNetworkStack(f.allowPacketWrite, 0)
}

func newRootNetworkNamespace(userNS *auth.UserNamespace, allowPacketWrite bool, extraNICs int) (*inet.Namespace, error) {
	net, err := newNetworkStack(allowPacketWrite, extraNICs)
	if err != nil {
		return nil, err
	}
	return inet.NewRootNamespace(net, &networkFactory{allowPacketWrite: allowPacketWrite}, userNS), nil
}
