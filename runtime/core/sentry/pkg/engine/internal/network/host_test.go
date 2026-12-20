package network

import (
	"errors"
	"io"
	"net"
	"net/netip"
	"sync"
	"testing"
	"time"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/gateway"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

// guest is a container's netstack on the peer end of a link pair.
type guest struct {
	stack   *stack.Stack
	address netip.Addr
}

func newHost(tb testing.TB) *Host {
	tb.Helper()
	h, err := New(nil)
	if err != nil {
		tb.Fatal(err)
	}
	tb.Cleanup(h.Close)
	h.setFirewall(true, true)
	return h
}

func protocolAddress(tb testing.TB, cidr string) tcpip.ProtocolAddress {
	tb.Helper()
	prefix := netip.MustParsePrefix(cidr)
	return tcpip.ProtocolAddress{
		Protocol:          ipv4.ProtocolNumber,
		AddressWithPrefix: prefix,
	}
}

// addBridge creates a bridge network with the firewall rules of the driver.
func addBridge(tb testing.TB, h *Host, name, cidr string, internal bool) {
	tb.Helper()
	address := protocolAddress(tb, cidr)
	if err := h.addBridge(name, defaultMTU, []tcpip.ProtocolAddress{address}); err != nil {
		tb.Fatal(err)
	}
	h.setRules(name, bridgeRules{addresses: []netip.Prefix{address.AddressWithPrefix}, masquerade: true, internal: internal})
}

// join adds a link pair to bridge and moves its peer into a new guest stack
// with address cidr and a default route through gateway.
func join(tb testing.TB, h *Host, bridge, peer, cidr, gateway string) *guest {
	tb.Helper()
	if err := h.addPair(bridge, peer+"-host", peer, defaultMTU); err != nil {
		tb.Fatal(err)
	}
	fds, mtu, err := h.peerLink(peer)
	if err != nil {
		tb.Fatal(err)
	}
	s := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocolCUBIC, udp.NewProtocol},
	})
	link, err := netring.NewEndpoint(netring.Options{
		FDs:         fds,
		Role:        netring.RolePeer,
		MTU:         mtu,
		LinkAddress: tcpip.GetRandMacAddr(),
		HostGSO:     true,
	})
	if err != nil {
		netring.CloseFDs(fds)
		s.Destroy()
		tb.Fatal(err)
	}
	tb.Cleanup(func() {
		s.Destroy()
		link.Wait()
	})
	if err := s.CreateNIC(1, link); err != nil {
		tb.Fatal(err)
	}
	address := protocolAddress(tb, cidr)
	if err := s.AddProtocolAddress(1, address, stack.AddressProperties{}); err != nil {
		tb.Fatal(err)
	}
	s.SetRouteTable([]tcpip.Route{
		{Destination: address.AddressWithPrefix.Masked(), NIC: 1},
		{Destination: netip.MustParsePrefix("0.0.0.0/0"), Gateway: netip.MustParseAddr(gateway), NIC: 1},
	})
	return &guest{stack: s, address: address.AddressWithPrefix.Addr()}
}

// reaches reports whether a UDP datagram from source arrives at a listener on
// destination within the timeout.
func reaches(t *testing.T, source *guest, destination *stack.Stack, address netip.Addr) bool {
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
	if !reaches(t, a, h.stack, netip.MustParseAddr("172.20.0.1")) {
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
	if !reaches(t, a, h.stack, netip.MustParseAddr("172.21.0.1")) {
		t.Fatal("a container did not reach the host's address on another bridge")
	}
	// An internal bridge container must not bypass bridgePolicy to reach gateway DNS.
	dnsConn, err := gonet.DialUDP(c.stack, nil, &tcpip.FullAddress{Addr: gatewayDNSv4, Port: 53}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = dnsConn.Close() }()
	// Minimal DNS header (12 bytes) would provoke a reply if not dropped.
	_, _ = dnsConn.Write([]byte{0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00})
	_ = dnsConn.SetReadDeadline(time.Now().Add(300 * time.Millisecond))
	buf := make([]byte, 64)
	if n, err := dnsConn.Read(buf); err == nil {
		t.Fatalf("internal bridge container reached gateway DNS (%d bytes)", n)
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

func TestReusedAddressReachesTheNewEndpoint(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	host := &guest{stack: h.stack}
	old := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	if !reaches(t, host, old.stack, old.address) {
		t.Fatal("the host did not reach a container")
	}
	h.forgetNeighbors("br0", netip.MustParseAddr("172.20.0.2"))
	if err := h.deletePair("veth-a"); err != nil {
		t.Fatal(err)
	}
	// join gives the new endpoint another random MAC.
	reused := join(t, h, "br0", "veth-b", "172.20.0.2/16", "172.20.0.1")
	if !reaches(t, host, reused.stack, reused.address) {
		t.Fatal("the host sent to the MAC of the endpoint that had the address before")
	}
}

func transferDirectTCP(t *testing.T, h *Host, dst *guest, total int) (time.Duration, uint64) {
	t.Helper()
	ln, err := gonet.ListenTCP(dst.stack, tcpip.FullAddress{Addr: dst.address, Port: 9001}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ln.Close() }()
	done := make(chan int64, 1)
	go func() {
		conn, err := ln.Accept()
		if err != nil {
			done <- -1
			return
		}
		defer func() { _ = conn.Close() }()
		n, _ := io.Copy(io.Discard, conn)
		done <- n
	}()
	c, _, err := gateway.DialTCP(t.Context(), h.stack, tcpip.FullAddress{Addr: dst.address, Port: 9001})
	if err != nil {
		t.Fatal(err)
	}
	retransBefore := h.stack.Stats().TCP.Retransmits.Value()
	buf := make([]byte, 32*1024)
	t0 := time.Now()
	for rem := total; rem > 0; {
		n, err := c.Write(buf[:min(len(buf), rem)])
		if err != nil {
			t.Fatal(err)
		}
		rem -= n
	}
	_ = c.Close()
	if got := <-done; got != int64(total) {
		t.Fatalf("direct bridge transfer got %d bytes, want %d", got, total)
	}
	return time.Since(t0), h.stack.Stats().TCP.Retransmits.Value() - retransBefore
}

func firstNonLoopbackIPv4() string {
	addrs, err := net.InterfaceAddrs()
	if err != nil {
		return ""
	}
	for _, addr := range addrs {
		if ipnet, ok := addr.(*net.IPNet); ok && ipnet.IP.To4() != nil && !ipnet.IP.IsLoopback() {
			return ipnet.IP.String()
		}
	}
	return ""
}

func transferGatewayTCP(t *testing.T, dst *guest, lanIP string, total int) time.Duration {
	t.Helper()
	hostLn, err := net.Listen("tcp4", lanIP+":0")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = hostLn.Close() }()
	go func() {
		hc, err := hostLn.Accept()
		if err != nil {
			return
		}
		defer func() { _ = hc.Close() }()
		buf := make([]byte, 32*1024)
		for rem := total; rem > 0; {
			n, err := hc.Write(buf[:min(len(buf), rem)])
			if err != nil {
				return
			}
			rem -= n
		}
	}()
	tcpAddr := hostLn.Addr().(*net.TCPAddr)
	t0 := time.Now()
	gc, _, err := gateway.DialTCP(t.Context(), dst.stack, tcpip.FullAddress{
		Addr: tcpAddr.AddrPort().Addr().Unmap(),
		Port: uint16(tcpAddr.Port),
	})
	if err != nil {
		t.Fatal(err)
	}
	got, err := io.Copy(io.Discard, gc)
	_ = gc.Close()
	if err != nil || got != int64(total) {
		t.Fatalf("gateway transfer got %d bytes err=%v, want %d", got, err, total)
	}
	return time.Since(t0)
}

func (h *Host) portTxPackets(name string) uint64 {
	h.mu.Lock()
	p := h.ports[name]
	h.mu.Unlock()
	if p == nil {
		return 0
	}
	return p.txPackets.Load()
}

func TestBridgeTCPUnicastAndNoBurstDrops(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	a := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	_ = join(t, h, "br0", "veth-b", "172.20.0.3/16", "172.20.0.1")

	const total = 8 * 1024 * 1024
	dtDirect, retrans := transferDirectTCP(t, h, a, total)
	t.Logf("direct 8MiB: %v (%.2f MB/s), retrans=%d", dtDirect, float64(total)/1048576/dtDirect.Seconds(), retrans)
	if retrans != 0 {
		t.Fatalf("direct bridge transfer retransmitted %d segments", retrans)
	}

	if lanIP := firstNonLoopbackIPv4(); lanIP != "" {
		dtGW := transferGatewayTCP(t, a, lanIP, total)
		t.Logf("gateway 8MiB (%s): %v (%.2f MB/s)", lanIP, dtGW, float64(total)/1048576/dtGW.Seconds())
	}

	activeTX := h.portTxPackets("veth-a-host")
	idleTX := h.portTxPackets("veth-b-host")
	t.Logf("port tx packets: active(veth-a-host)=%d idle(veth-b-host)=%d", activeTX, idleTX)
	if activeTX == 0 {
		t.Fatal("expected traffic on active port veth-a-host")
	}
	// Only initial ARP broadcasts before FDB learning may reach the idle port;
	// unicast traffic for veth-a or br0 must not flood veth-b.
	if idleTX > 8 {
		t.Fatalf("idle port veth-b-host flooded with %d packets (active=%d)", idleTX, activeTX)
	}
}

func TestFlattenedFabricC2CHostGSOAndHostDial(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	a := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	b := join(t, h, "br0", "veth-b", "172.20.0.3/16", "172.20.0.1")

	// Direct same-bridge container-to-container TCP over 64 KiB HostGSO memfd netrings.
	ln, err := gonet.ListenTCP(b.stack, tcpip.FullAddress{Addr: b.address, Port: 9002}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ln.Close() }()
	const total = 4 << 20
	done := make(chan int64, 1)
	go func() {
		conn, err := ln.Accept()
		if err != nil {
			done <- -1
			return
		}
		defer func() { _ = conn.Close() }()
		n, _ := io.Copy(io.Discard, conn)
		done <- n
	}()
	c, _, err := gateway.DialTCP(t.Context(), a.stack, tcpip.FullAddress{Addr: b.address, Port: 9002})
	if err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, 64*1024)
	for rem := total; rem > 0; {
		n, err := c.Write(buf[:min(len(buf), rem)])
		if err != nil {
			t.Fatal(err)
		}
		rem -= n
	}
	_ = c.Close()
	if got := <-done; got != total {
		t.Fatalf("c2c 64K GSO transfer got %d bytes, want %d", got, total)
	}

	// Host.Dial reaches both embedded gateway DNS (10.0.2.3:53) and containers.
	dnsConn, err := h.Dial("udp", "10.0.2.3:53")
	if err != nil {
		t.Fatalf("Host.Dial(udp, 10.0.2.3:53): %v", err)
	}
	_ = dnsConn.Close()
}

type noopDispatcher struct{}

func (noopDispatcher) DeliverNetworkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer) {}
func (noopDispatcher) DeliverLinkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer)    {}

func BenchmarkVirtualBridgeHandlePortFrameGateway(b *testing.B) {
	vb := newVirtualBridge("br-bench", defaultMTU)
	vb.gate.Attach(noopDispatcher{})
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: defaultMTU}
	vb.addPort(srcPort)

	frame := make([]byte, header.EthernetMinimumSize+header.IPv4MinimumSize)
	eth := header.Ethernet(frame)
	eth.Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x0a"),
		DstAddr: vb.gate.LinkAddress(),
		Type:    header.IPv4ProtocolNumber,
	})
	hdr := abi.FrameHeader{FrameLen: uint32(len(frame))}
	vb.handlePortFrame(srcPort, hdr, frame) // warm FDB

	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		vb.handlePortFrame(srcPort, hdr, frame)
	}
}

func BenchmarkVirtualBridgeFDBLookup(b *testing.B) {
	vb := newVirtualBridge("br-bench", defaultMTU)
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: defaultMTU}
	dstPort := &fabricPort{host: "veth-b-host", peer: "veth-b", bridge: vb, mtu: defaultMTU}
	vb.addPort(srcPort)
	vb.addPort(dstPort)

	frame := make([]byte, header.EthernetMinimumSize+46)
	eth := header.Ethernet(frame)
	eth.Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x0a"),
		DstAddr: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x0b"),
		Type:    header.IPv4ProtocolNumber,
	})
	srcMAC := macAddr(frame[header.EthernetAddressSize : 2*header.EthernetAddressSize])
	dstMAC := macAddr(frame[0:header.EthernetAddressSize])
	vb.learnMAC(srcMAC, srcPort)
	vb.learnMAC(dstMAC, dstPort)

	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		s := macAddr(frame[header.EthernetAddressSize : 2*header.EthernetAddressSize])
		d := macAddr(frame[0:header.EthernetAddressSize])
		vb.learnMAC(s, srcPort)
		if vb.lookupFDB(d) != dstPort {
			b.Fatal("FDB miss")
		}
	}
}

func benchBridgeC2CHostGSO(b *testing.B, streams int) {
	const chunkSize = 64 << 10
	h := newHost(b)
	addBridge(b, h, "br0", "172.20.0.1/16", false)
	a := join(b, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	dst := join(b, h, "br0", "veth-b", "172.20.0.3/16", "172.20.0.1")

	ln, err := gonet.ListenTCP(dst.stack, tcpip.FullAddress{Addr: dst.address, Port: 9102}, ipv4.ProtocolNumber)
	if err != nil {
		b.Fatal(err)
	}
	b.Cleanup(func() { _ = ln.Close() })

	var srvWG sync.WaitGroup
	conns := make([]*gonet.TCPConn, streams)
	for i := range streams {
		srvWG.Add(1)
		go func() {
			defer srvWG.Done()
			conn, acceptErr := ln.Accept()
			if acceptErr != nil {
				return
			}
			defer func() { _ = conn.Close() }()
			_, _ = io.Copy(io.Discard, conn)
		}()
		c, _, dialErr := gateway.DialTCP(b.Context(), a.stack, tcpip.FullAddress{Addr: dst.address, Port: 9102})
		if dialErr != nil {
			b.Fatal(dialErr)
		}
		conns[i] = c
	}

	payload := make([]byte, chunkSize)
	b.SetBytes(int64(chunkSize * streams))
	b.ReportAllocs()
	b.ResetTimer()
	var txWG sync.WaitGroup
	for _, c := range conns {
		txWG.Add(1)
		go func(conn *gonet.TCPConn) {
			defer txWG.Done()
			for range b.N {
				if _, werr := conn.Write(payload); werr != nil {
					return
				}
			}
		}(c)
	}
	txWG.Wait()
	b.StopTimer()
	for _, c := range conns {
		_ = c.Close()
	}
	srvWG.Wait()
}

func BenchmarkBridgeC2CHostGSO1s(b *testing.B) { benchBridgeC2CHostGSO(b, 1) }
func BenchmarkBridgeC2CHostGSO4s(b *testing.B) { benchBridgeC2CHostGSO(b, 4) }
