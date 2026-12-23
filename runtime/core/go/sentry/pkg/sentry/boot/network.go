//go:build linux || android

package boot

import (
	"fmt"
	"net/netip"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/socket/hostinet"
	"gvisor.dev/gvisor/pkg/sentry/socket/netfilter"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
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

func (c *networkConfig) newStack(allowPacketWrite bool) (*netstack.Stack, error) {
	stackImpl := stack.New(stack.Options{
		NetworkProtocols: []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{
			tcp.NewProtocolCUBIC, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6,
		},
		Clock: tcpip.NewStdClock(), Stats: netstack.Metrics,
		HandleLocal: true, RawFactory: raw.EndpointFactory{},
		AllowPacketEndpointWrite: allowPacketWrite,
		DefaultIPTables:          netfilter.DefaultLinuxTables,
	})
	net := netstack.NewStack(stackImpl, networkSequence.Add(1))
	if err := c.configureLinks(stackImpl); err != nil {
		net.Destroy()
		return nil, err
	}
	return net, nil
}

type networkConfig struct {
	loopbackUp bool
	extraNICs  int
	mode       gateway.NetworkMode
	ports      []gateway.Port
	// gateway 是 sandbox 模式在 configureLinks 中创建的网关，由 Runtime 关闭。
	gateway *gateway.Gateway
	// localDNS 是 host 模式在 newRootNamespace 中创建的本地 DNS 代理，由 Runtime 关闭。
	localDNS *gateway.LocalDNS
	// hostBinder 是 host 模式安装在 hostinet.Stack 上的出站 socket 绑定器。
	hostBinder *gateway.HostSocketBinder
}

// ConfigureNetwork implements inet.NetworkArgs.ConfigureNetwork.
func (c *networkConfig) ConfigureNetwork(s inet.Stack) error {
	net, ok := s.(*netstack.Stack)
	if !ok {
		return fmt.Errorf("boot: 恢复的网络栈类型 %T 不是 netstack", s)
	}
	// IPTables is outside the saved stack state. Restore the same Linux
	// defaults as a new stack before any restored endpoint sends packets.
	net.Stack.SetIPTables(netfilter.DefaultLinuxTables(net.Stack.Clock(), net.Stack.InsecureRNG()))
	return c.configureLinks(net.Stack)
}

func (c *networkConfig) configureLinks(stackImpl *stack.Stack) error {
	nic := stackImpl.NextNICID()
	if nic != linux.LOOPBACK_IFINDEX {
		return fmt.Errorf("boot: loopback NIC 编号 %d", nic)
	}
	if err := stackImpl.CreateNICWithOptions(nic, ethernet.NewWithNetworkMTU(loopback.New()), stack.NICOptions{
		Name: "lo", DeliverLinkPackets: true, Disabled: !c.loopbackUp,
	}); err != nil {
		return fmt.Errorf("boot: 创建 loopback: %v", err)
	}
	if c.loopbackUp {
		for _, address := range []tcpip.ProtocolAddress{
			{Protocol: ipv4.ProtocolNumber, AddressWithPrefix: netip.PrefixFrom(header.IPv4Loopback, 8)},
			{Protocol: ipv6.ProtocolNumber, AddressWithPrefix: tcpip.FullPrefix(header.IPv6Loopback)},
		} {
			if err := stackImpl.AddProtocolAddress(nic, address, stack.AddressProperties{}); err != nil {
				return fmt.Errorf("boot: loopback 地址 %v: %v", address, err)
			}
			stackImpl.AddRoute(tcpip.Route{Destination: address.AddressWithPrefix.Masked(), NIC: nic})
		}
	}
	for index := range c.extraNICs {
		id := stackImpl.NextNICID()
		address := tcpip.LinkAddress([]byte{0x02, 0, byte(id >> 24), byte(id >> 16), byte(id >> 8), byte(id)})
		endpoint := ethernet.New(channel.New(0, 1514, address))
		if err := stackImpl.CreateNICWithOptions(id, endpoint, stack.NICOptions{Name: fmt.Sprintf("eth%d", index)}); err != nil {
			endpoint.Close()
			return fmt.Errorf("boot: 创建 eth%d: %v", index, err)
		}
	}
	if c.mode == gateway.NetworkSandbox {
		gw, err := gateway.Attach(stackImpl, c.ports)
		if err != nil {
			return err
		}
		c.gateway = gw
	}
	return nil
}

// networkFactory creates the stacks of guest-created network namespaces.
//
// +stateify savable
type networkFactory struct{ allowPacketWrite bool }

// CreateStack implements inet.NetworkStackCreator.CreateStack.
func (f *networkFactory) CreateStack() (inet.Stack, error) {
	return (&networkConfig{mode: gateway.NetworkNone}).newStack(f.allowPacketWrite)
}

// gVisor restores non-root network namespaces with the default loopback addresses.
func (f *networkFactory) CreateStackForRestore() (inet.Stack, error) {
	return (&networkConfig{loopbackUp: true, mode: gateway.NetworkNone}).newStack(f.allowPacketWrite)
}

func (c *networkConfig) newRootNamespace(userNS *auth.UserNamespace, allowPacketWrite bool) (*inet.Namespace, error) {
	if c.mode == gateway.NetworkHost {
		hostStack := hostinet.NewStack()
		hostStack.SetInterfaceProvider(newHostInterfaceProvider())
		if err := hostStack.Configure(false); err != nil {
			hostStack.Destroy()
			return nil, fmt.Errorf("boot: 初始化 hostinet: %w", err)
		}
		localDNS, err := gateway.ServeLocalDNS()
		if err != nil {
			hostStack.Destroy()
			return nil, err
		}
		hostBinder := gateway.NewHostSocketBinder()
		hostStack.SetAddrRewriter(localDNS)
		hostStack.SetSocketBinder(hostBinder)
		c.localDNS = localDNS
		c.hostBinder = hostBinder
		return inet.NewRootNamespace(hostStack, &networkFactory{allowPacketWrite: allowPacketWrite}, userNS), nil
	}
	net, err := c.newStack(allowPacketWrite)
	if err != nil {
		return nil, err
	}
	return inet.NewRootNamespace(net, &networkFactory{allowPacketWrite: allowPacketWrite}, userNS), nil
}

// SetNetworkBinding 动态更新容器的 Android 多网络绑定，覆盖 sandbox 网关及
// host 模式的出站 socket 绑定器与本地 DNS 代理。
func (r *Runtime) SetNetworkBinding(b gateway.NetworkBinding) {
	if r == nil {
		return
	}
	if r.gateway != nil {
		r.gateway.SetNetworkBinding(b)
	}
	if r.localDNS != nil {
		r.localDNS.SetNetworkBinding(b)
	}
	if r.hostBinder != nil {
		r.hostBinder.SetBinding(b)
	}
}
