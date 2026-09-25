//go:build linux || android

package boot

import (
	"fmt"
	"sync/atomic"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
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

func newNetworkStack() (*netstack.Stack, error) {
	stackImpl := stack.New(stack.Options{
		NetworkProtocols: []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{
			tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6,
		},
		Clock: tcpip.NewStdClock(), Stats: netstack.Metrics,
		HandleLocal: true, RawFactory: raw.EndpointFactory{},
	})
	net := netstack.NewStack(stackImpl, networkSequence.Add(1))
	nic := stackImpl.NextNICID()
	if nic != linux.LOOPBACK_IFINDEX {
		return nil, fmt.Errorf("boot: loopback NIC 编号 %d", nic)
	}
	if err := stackImpl.CreateNICWithOptions(nic, ethernet.New(loopback.New()), stack.NICOptions{
		Name: "lo", DeliverLinkPackets: true,
	}); err != nil {
		return nil, fmt.Errorf("boot: 创建 loopback: %v", err)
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
			return nil, fmt.Errorf("boot: loopback 地址: %v", err)
		}
	}
	return net, nil
}

type networkFactory struct{}

func (networkFactory) CreateStack() (inet.Stack, error) { return newNetworkStack() }

func newRootNetworkNamespace(userNS *auth.UserNamespace) (*inet.Namespace, error) {
	net, err := newNetworkStack()
	if err != nil {
		return nil, err
	}
	return inet.NewRootNamespace(net, networkFactory{}, userNS), nil
}
