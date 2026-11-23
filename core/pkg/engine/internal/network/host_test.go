package network

import (
	"errors"
	"net"
	"net/netip"
	"os"
	"testing"
	"time"

	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/link/fdbased"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

// guest is a container's netstack on the peer end of a link pair.
type guest struct {
	stack   *stack.Stack
	address tcpip.Address
}

func newHost(t *testing.T) *Host {
	t.Helper()
	h, err := New(nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(h.Close)
	h.setFirewall(true, true)
	return h
}

func protocolAddress(t *testing.T, cidr string) tcpip.ProtocolAddress {
	t.Helper()
	prefix := netip.MustParsePrefix(cidr)
	return tcpip.ProtocolAddress{
		Protocol:          ipv4.ProtocolNumber,
		AddressWithPrefix: tcpip.AddressWithPrefix{Address: tcpip.AddrFromSlice(prefix.Addr().AsSlice()), PrefixLen: prefix.Bits()},
	}
}

// addBridge creates a bridge network with the firewall rules of the driver.
func addBridge(t *testing.T, h *Host, name, cidr string, internal bool) {
	t.Helper()
	address := protocolAddress(t, cidr)
	if err := h.addBridge(name, defaultMTU, []tcpip.ProtocolAddress{address}); err != nil {
		t.Fatal(err)
	}
	h.setRules(name, bridgeRules{addresses: []tcpip.AddressWithPrefix{address.AddressWithPrefix}, masquerade: true, internal: internal})
}

// join adds a link pair to bridge and moves its peer into a new guest stack
// with address cidr and a default route through gateway.
func join(t *testing.T, h *Host, bridge, peer, cidr, gateway string) *guest {
	t.Helper()
	if err := h.addPair(bridge, peer+"-host", peer, defaultMTU); err != nil {
		t.Fatal(err)
	}
	fd, mtu, err := h.peerLink(peer)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.NewFile(uintptr(fd), peer).Close() })
	s := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol},
	})
	t.Cleanup(s.Destroy)
	link, err := fdbased.New(&fdbased.Options{FDs: []int{fd}, MTU: mtu, EthernetHeader: true, Address: tcpip.GetRandMacAddr(), PacketDispatchMode: fdbased.RecvMMsg})
	if err != nil {
		t.Fatal(err)
	}
	if err := s.CreateNIC(1, link); err != nil {
		t.Fatal(err)
	}
	address := protocolAddress(t, cidr)
	if err := s.AddProtocolAddress(1, address, stack.AddressProperties{}); err != nil {
		t.Fatal(err)
	}
	s.SetRouteTable([]tcpip.Route{
		{Destination: address.AddressWithPrefix.Subnet(), NIC: 1},
		{Destination: protocolAddress(t, "0.0.0.0/0").AddressWithPrefix.Subnet(), Gateway: protocolAddress(t, gateway+"/32").AddressWithPrefix.Address, NIC: 1},
	})
	return &guest{stack: s, address: address.AddressWithPrefix.Address}
}

// reaches reports whether a UDP datagram from source arrives at a listener on
// destination within the timeout.
func reaches(t *testing.T, source *guest, destination *stack.Stack, address tcpip.Address) bool {
	t.Helper()
	listener, err := gonet.DialUDP(destination, &tcpip.FullAddress{Addr: address, Port: 7000}, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	sender, err := gonet.DialUDP(source.stack, nil, &tcpip.FullAddress{Addr: address, Port: 7000}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = sender.Close() }()
	// The first datagram can wait for address resolution; send a few.
	buffer := make([]byte, 16)
	for range 5 {
		if _, err := sender.Write([]byte("probe")); err != nil {
			t.Fatal(err)
		}
		_ = listener.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
		n, _, err := listener.ReadFrom(buffer)
		if err == nil {
			return string(buffer[:n]) == "probe"
		}
		var timeout net.Error
		if !errors.As(err, &timeout) || !timeout.Timeout() {
			t.Fatal(err)
		}
	}
	return false
}

func TestBridgeConnectsItsPortsAndTheHost(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	a := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	b := join(t, h, "br0", "veth-b", "172.20.0.3/16", "172.20.0.1")
	if !reaches(t, a, b.stack, b.address) {
		t.Fatal("a container did not reach another on its bridge")
	}
	if !reaches(t, a, h.stack, protocolAddress(t, "172.20.0.1/16").AddressWithPrefix.Address) {
		t.Fatal("a container did not reach its gateway")
	}
}

func TestBridgesAreIsolated(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	addBridge(t, h, "br1", "172.21.0.1/16", false)
	addBridge(t, h, "br2", "172.22.0.1/16", true)
	a := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	b := join(t, h, "br1", "veth-b", "172.21.0.2/16", "172.21.0.1")
	c := join(t, h, "br2", "veth-c", "172.22.0.2/16", "172.22.0.1")
	if reaches(t, a, b.stack, b.address) {
		t.Fatal("a container reached a container on another bridge")
	}
	if reaches(t, a, c.stack, c.address) {
		t.Fatal("a container reached a container on an internal bridge")
	}
	// The host's addresses on other bridges are local, as on Linux.
	if !reaches(t, a, h.stack, protocolAddress(t, "172.21.0.1/16").AddressWithPrefix.Address) {
		t.Fatal("a container did not reach the host's address on another bridge")
	}
}

func TestDeletedPairLeavesTheBridge(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	if err := h.deletePair("veth-a"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := h.peerLink("veth-a"); err == nil {
		t.Fatal("the peer of a deleted pair is still available")
	}
	if err := h.deleteBridge("br0"); err != nil {
		t.Fatal(err)
	}
	if err := h.addBridge("br0", defaultMTU, nil); err != nil {
		t.Fatalf("recreating a deleted bridge: %v", err)
	}
}
