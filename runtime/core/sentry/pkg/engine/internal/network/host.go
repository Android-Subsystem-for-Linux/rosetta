// Package network is Docker networking for the engine. An app cannot create
// network namespaces, bridges or veth pairs in the kernel, so the engine runs
// one gVisor netstack in the role of the network namespace that RootlessKit
// creates for rootless Docker: each bridge network is a bridge device in it,
// each endpoint a link pair whose peer end moves into the Sentry of a
// container, and eth0 leads to a NAT gateway that reaches Android through the
// app's sockets, as slirp4netns does. The package implements libnetwork's
// bridge driver and the network namespaces of tasks on this netstack.
package network

import (
	"context"
	"fmt"
	"net/netip"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/gateway"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/icmp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

// externalInterface is the interface of the gateway, tap0 in RootlessKit.
const externalInterface = "eth0"

// linkSocketBuffer sizes both ends of each container SOCK_DGRAM link pair so a
// 1 MiB gVisor TCP window does not overflow the default 224 KiB socket buffer
// and trigger repeated RTO stalls when engine and Sentry share CPUs.
const linkSocketBuffer = 4 << 20

// Host is the engine's network namespace.
type Host struct {
	stack      *stack.Stack
	gateway    *gateway.Gateway
	containers Containers
	// ctx ends the proxies of published ports when the host closes.
	ctx     context.Context
	cancel  context.CancelFunc
	proxyWG sync.WaitGroup

	mu       sync.Mutex
	closing  bool
	bridges  map[string]*bridgeDevice
	pairs    map[string]*pair // by the name of either end
	firewall [2]bool          // for IPv4 and IPv6, see setFirewall
}

type bridgeDevice struct {
	nic   tcpip.NICID
	rules bridgeRules
}

// pair is a link pair between a bridge and a sandbox, a veth pair on Linux:
// a SOCK_DGRAM socket pair with one Ethernet frame per datagram. The host end
// is a port of the bridge. The host keeps the peer end until the pair is
// deleted and hands a copy of it to each Sentry that the peer moves into.
type pair struct {
	host, peer string
	mtu        uint32
	nic        tcpip.NICID
	link       *portLink
	peerFD     int
}

// New creates the network namespace with eth0 through the NAT gateway.
func New(containers Containers) (*Host, error) {
	s := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6},
		DefaultIPTables:    stack.DefaultTables,
	})
	for _, protocol := range []tcpip.NetworkProtocolNumber{ipv4.ProtocolNumber, ipv6.ProtocolNumber} {
		if err := s.SetForwardingDefaultAndAllNICs(protocol, true); err != nil {
			s.Destroy()
			return nil, fmt.Errorf("network: enabling forwarding: %v", err)
		}
	}
	gw, err := gateway.Attach(s, nil)
	if err != nil {
		s.Destroy()
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	return &Host{
		stack: s, gateway: gw, containers: containers,
		ctx: ctx, cancel: cancel,
		bridges: make(map[string]*bridgeDevice),
		pairs:   make(map[string]*pair),
	}, nil
}

// Close closes the published ports, the gateway, the bridges and the links.
func (h *Host) Close() {
	h.mu.Lock()
	h.closing = true
	h.mu.Unlock()
	h.cancel()
	h.proxyWG.Wait()
	h.gateway.Close()
	h.mu.Lock()
	defer h.mu.Unlock()
	for name, p := range h.pairs {
		if name == p.host {
			h.closePairLocked(p)
		}
	}
	h.stack.Destroy()
}

func (h *Host) spawnProxy(proxies *sync.WaitGroup, fn func()) bool {
	h.mu.Lock()
	if h.closing {
		h.mu.Unlock()
		return false
	}
	h.proxyWG.Add(1)
	proxies.Add(1)
	h.mu.Unlock()
	go func() {
		defer h.proxyWG.Done()
		defer proxies.Done()
		fn()
	}()
	return true
}

// addBridge creates a bridge device with the given addresses, which route
// their subnets to it.
func (h *Host) addBridge(name string, mtu uint32, addresses []tcpip.ProtocolAddress) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if _, ok := h.bridges[name]; ok {
		return fmt.Errorf("network: bridge %s exists: %w", name, unix.EEXIST)
	}
	id := h.stack.NextNICID()
	// BridgeEndpoint counts the Ethernet header in its MTU.
	endpoint := stack.NewBridgeEndpoint(mtu + header.EthernetMinimumSize)
	if err := h.stack.CreateNICWithOptions(id, endpoint, stack.NICOptions{Name: name, Kind: "bridge", Multicast: true}); err != nil {
		return fmt.Errorf("network: creating bridge %s: %v", name, err)
	}
	for _, address := range addresses {
		if err := h.stack.AddProtocolAddress(id, address, stack.AddressProperties{}); err != nil {
			_ = h.stack.RemoveNIC(id)
			return fmt.Errorf("network: bridge %s address %s: %v", name, address.AddressWithPrefix, err)
		}
		h.stack.AddRoute(tcpip.Route{Destination: address.AddressWithPrefix.Masked(), NIC: id})
	}
	h.bridges[name] = &bridgeDevice{nic: id}
	return nil
}

// deleteBridge deletes a bridge device and its firewall rules. Its ports must
// have been deleted.
func (h *Host) deleteBridge(name string) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	bridge, ok := h.bridges[name]
	if !ok {
		return fmt.Errorf("network: no bridge %s: %w", name, unix.ENODEV)
	}
	delete(h.bridges, name)
	h.applyRulesLocked()
	_ = h.stack.RemoveNIC(bridge.nic) // The NIC exists while the bridge is in h.bridges.
	return nil
}

// addPair creates a link pair: host becomes a port of bridge, and peer waits
// to move into a sandbox.
func (h *Host) addPair(bridge, host, peer string, mtu uint32) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	device, ok := h.bridges[bridge]
	if !ok {
		return fmt.Errorf("network: no bridge %s: %w", bridge, unix.ENODEV)
	}
	for _, name := range []string{host, peer} {
		if _, ok := h.pairs[name]; ok {
			return fmt.Errorf("network: link %s exists: %w", name, unix.EEXIST)
		}
	}
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_DGRAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return fmt.Errorf("network: link pair %s: %w", host, err)
	}
	for _, fd := range fds {
		for _, opt := range []int{unix.SO_SNDBUF, unix.SO_RCVBUF} {
			if err := unix.SetsockoptInt(fd, unix.SOL_SOCKET, opt, linkSocketBuffer); err != nil {
				_ = unix.Close(fds[0])
				_ = unix.Close(fds[1])
				return fmt.Errorf("network: link pair %s buffer size %d: %w", host, linkSocketBuffer, err)
			}
		}
	}
	p := &pair{host: host, peer: peer, mtu: mtu, peerFD: fds[1]}
	if p.link, err = newPortLink(fds[0], mtu); err != nil {
		_ = unix.Close(p.peerFD)
		return fmt.Errorf("network: link %s: %w", host, err)
	}
	p.nic = h.stack.NextNICID()
	if err := h.stack.CreateNICWithOptions(p.nic, p.link, stack.NICOptions{Name: host}); err != nil {
		p.link.Close()
		p.link.Wait()
		_ = unix.Close(p.peerFD)
		return fmt.Errorf("network: creating link %s: %v", host, err)
	}
	if err := h.stack.SetNICCoordinator(p.nic, device.nic); err != nil {
		h.closePairLocked(p)
		return fmt.Errorf("network: adding %s to bridge %s: %v", host, bridge, err)
	}
	h.pairs[host] = p
	h.pairs[peer] = p
	return nil
}

// deletePair deletes the link pair with an end named name.
func (h *Host) deletePair(name string) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	p, ok := h.pairs[name]
	if !ok {
		return fmt.Errorf("network: no link %s: %w", name, unix.ENODEV)
	}
	delete(h.pairs, p.host)
	delete(h.pairs, p.peer)
	h.closePairLocked(p)
	return nil
}

// forgetNeighbors drops the link addresses that bridge has resolved for
// addresses. IPAM gives a released address to the next endpoint, which has
// another MAC. On Linux, moby updates the neighbour caches with unsolicited
// ARP and NA when that endpoint comes up, but the netstack does not let an
// unsolicited advertisement override a cached link address (RFC 4861 7.2.5),
// and until NUD gives the old one up, about 30 s, connections to the address
// go to the old MAC.
func (h *Host) forgetNeighbors(bridge string, addresses ...netip.Addr) {
	h.mu.Lock()
	defer h.mu.Unlock()
	device, ok := h.bridges[bridge]
	if !ok {
		return
	}
	for _, address := range addresses {
		if !address.IsValid() {
			continue
		}
		protocol := ipv4.ProtocolNumber
		if address.Is6() {
			protocol = ipv6.ProtocolNumber
		}
		// Fails only when nothing was resolved for the address.
		_ = h.stack.RemoveNeighbor(device.nic, protocol, address)
	}
}

// closePairLocked removes the port, which closes its link, and closes the
// peer end.
func (h *Host) closePairLocked(p *pair) {
	_ = h.stack.RemoveNIC(p.nic) // Fails only for a NIC that the stack has already removed.
	p.link.Wait()
	_ = unix.Close(p.peerFD)
}

// peerLink returns a copy of the peer end of a link pair for a Sentry, which
// owns the copy, together with the MTU of the pair.
func (h *Host) peerLink(peer string) (int, uint32, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	p, ok := h.pairs[peer]
	if !ok || p.peer != peer {
		return -1, 0, fmt.Errorf("network: no link %s: %w", peer, unix.ENODEV)
	}
	fd, err := unix.FcntlInt(uintptr(p.peerFD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return -1, 0, fmt.Errorf("network: copying link %s: %w", peer, err)
	}
	return fd, p.mtu, nil
}
