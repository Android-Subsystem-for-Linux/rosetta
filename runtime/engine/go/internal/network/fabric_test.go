package network

import (
	"bytes"
	"net/netip"
	"sync"
	"sync/atomic"
	"testing"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

const fabricTestMTU = 1500

type noopDispatcher struct{}

func (noopDispatcher) DeliverNetworkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer) {}
func (noopDispatcher) DeliverLinkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer)    {}

type countingDispatcher struct {
	count atomic.Int64
}

func (d *countingDispatcher) DeliverNetworkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer) {
	d.count.Add(1)
}

func (*countingDispatcher) DeliverLinkPacket(tcpip.NetworkProtocolNumber, *stack.PacketBuffer) {}

func (b *virtualBridge) lookupFDB(mac macAddr) *fabricPort {
	return b.snap.Load().fdb[mac]
}

func newTestNetringPort(t *testing.T, vb *virtualBridge, name string) (*fabricPort, *netring.Channel) {
	t.Helper()
	pair, err := netring.NewPair(0)
	if err != nil {
		t.Fatalf("netring.NewPair: %v", err)
	}
	hostCh, err := netring.Open(pair.Host, netring.RoleHost)
	if err != nil {
		netring.CloseFDs(pair.Host)
		netring.CloseFDs(pair.Peer)
		t.Fatalf("netring.Open(host): %v", err)
	}
	peerCh, err := netring.Open(pair.Peer, netring.RolePeer)
	if err != nil {
		hostCh.Release()
		netring.CloseFDs(pair.Peer)
		t.Fatalf("netring.Open(peer): %v", err)
	}
	p := &fabricPort{
		host:   name + "-host",
		peer:   name,
		bridge: vb,
		mtu:    fabricTestMTU,
		ch:     hostCh,
	}
	vb.addPort(p)
	t.Cleanup(func() {
		vb.removePort(p)
		hostCh.Shutdown()
		peerCh.Shutdown()
		hostCh.Release()
		peerCh.Release()
	})
	return p, peerCh
}

func TestVirtualBridgeForwardingAndGateLink(t *testing.T) {
	vb := newVirtualBridge("br-fwd", fabricTestMTU)
	disp := &countingDispatcher{}
	vb.gate.Attach(disp)
	vb.setGatewayConfig([]netip.Prefix{netip.MustParsePrefix("172.25.0.1/16")}, false)

	portA, peerA := newTestNetringPort(t, vb, "veth-a")
	portB, peerB := newTestNetringPort(t, vb, "veth-b")

	macA := macAddr{0x02, 0x00, 0x00, 0x00, 0x00, 0x0a}
	macB := macAddr{0x02, 0x00, 0x00, 0x00, 0x00, 0x0b}
	vb.learnMAC(macB, portB)

	// 1. Unicast from A -> learned B must go directly to peerB without hitting gateway.
	unicast := make([]byte, header.EthernetMinimumSize+header.IPv4MinimumSize)
	header.Ethernet(unicast).Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress(macA[:]),
		DstAddr: tcpip.LinkAddress(macB[:]),
		Type:    header.IPv4ProtocolNumber,
	})
	vb.handlePortFrame(portA, abi.FrameHeader{FrameLen: uint32(len(unicast))}, unicast)

	if got := vb.lookupFDB(macA); got != portA {
		t.Fatalf("lookupFDB(macA) = %v, want %v", got, portA)
	}
	var gotB []byte
	peerB.RecvBatch(4, func(_ abi.FrameHeader, frame []byte) {
		gotB = append([]byte(nil), frame...)
	})
	if !bytes.Equal(gotB, unicast) {
		t.Fatalf("peerB received %x, want %x", gotB, unicast)
	}
	if disp.count.Load() != 0 {
		t.Fatalf("gateway dispatcher count = %d after unicast C2C, want 0", disp.count.Load())
	}

	// 2. Broadcast ARP targeting another container (not gateway IP) must flood to B
	// without being delivered to the gateway NIC.
	arpFrame := make([]byte, header.EthernetMinimumSize+header.ARPSize)
	header.Ethernet(arpFrame).Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress(macA[:]),
		DstAddr: header.EthernetBroadcastAddress,
		Type:    header.ARPProtocolNumber,
	})
	arpHdr := header.ARP(arpFrame[header.EthernetMinimumSize:])
	arpHdr.SetIPv4OverEthernet()
	arpHdr.SetOp(header.ARPRequest)
	copy(arpHdr.HardwareAddressSender(), macA[:])
	copy(arpHdr.ProtocolAddressSender(), []byte{172, 25, 0, 2})
	copy(arpHdr.ProtocolAddressTarget(), []byte{172, 25, 0, 3})
	vb.handlePortFrame(portA, abi.FrameHeader{FrameLen: uint32(len(arpFrame))}, arpFrame)

	if disp.count.Load() != 0 {
		t.Fatalf("gateway dispatcher hijacked non-gateway ARP: count = %d", disp.count.Load())
	}
	gotB = nil
	peerB.RecvBatch(4, func(_ abi.FrameHeader, frame []byte) {
		gotB = append([]byte(nil), frame...)
	})
	if !bytes.Equal(gotB, arpFrame) {
		t.Fatalf("peerB missed flooded ARP frame")
	}

	// 3. Broadcast ARP targeting gateway IP must be delivered to both gateway and peerB.
	copy(arpHdr.ProtocolAddressTarget(), []byte{172, 25, 0, 1})
	vb.handlePortFrame(portA, abi.FrameHeader{FrameLen: uint32(len(arpFrame))}, arpFrame)
	if disp.count.Load() != 1 {
		t.Fatalf("gateway dispatcher count = %d after gateway ARP, want 1", disp.count.Load())
	}
	peerB.RecvBatch(4, func(abi.FrameHeader, []byte) {})

	// 4. WritePackets unicast to learned macA delivers only to peerA.
	pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{
		ReserveHeaderBytes: header.EthernetMinimumSize,
	})
	eth := header.Ethernet(pkt.LinkHeader().Push(header.EthernetMinimumSize))
	eth.Encode(&header.EthernetFields{
		SrcAddr: vb.gate.LinkAddress(),
		DstAddr: tcpip.LinkAddress(macA[:]),
		Type:    header.IPv4ProtocolNumber,
	})
	var list stack.PacketBufferList
	list.PushBack(pkt)
	written, tcperr := vb.gate.WritePackets(list)
	pkt.DecRef()
	if tcperr != nil || written != 1 {
		t.Fatalf("WritePackets = (%d, %v), want (1, nil)", written, tcperr)
	}
	var gotA int
	peerA.RecvBatch(4, func(abi.FrameHeader, []byte) { gotA++ })
	if gotA != 1 {
		t.Fatalf("peerA received %d frames from WritePackets, want 1", gotA)
	}
}

func TestVirtualBridgeSnapshotConcurrentMutationsAndLookups(t *testing.T) {
	vb := newVirtualBridge("br-cow", fabricTestMTU)
	vb.gate.Attach(noopDispatcher{})
	steady := &fabricPort{host: "steady-host", peer: "steady", bridge: vb, mtu: fabricTestMTU}
	vb.addPort(steady)
	steadyMAC := macAddr{0x02, 0x00, 0x00, 0x00, 0x00, 0x01}
	vb.learnMAC(steadyMAC, steady)

	frame := make([]byte, header.EthernetMinimumSize+header.IPv4MinimumSize)
	header.Ethernet(frame).Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress(steadyMAC[:]),
		DstAddr: vb.gate.LinkAddress(),
		Type:    header.IPv4ProtocolNumber,
	})
	hdr := abi.FrameHeader{FrameLen: uint32(len(frame))}

	var wg sync.WaitGroup
	stop := make(chan struct{})
	for range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for {
				select {
				case <-stop:
					return
				default:
					if got := vb.lookupFDB(steadyMAC); got != steady {
						t.Errorf("lookupFDB(steadyMAC) = %v, want %v", got, steady)
						return
					}
					vb.handlePortFrame(steady, hdr, frame)
					_ = vb.gate.IsAttached()
					_ = vb.gate.LinkAddress()
					_ = vb.gate.MTU()
				}
			}
		}()
	}

	// Mutate ports, FDB, gateway config, and gateLink state concurrently with lockless readers.
	for i := range 200 {
		ephemeral := &fabricPort{host: "ephemeral-host", peer: "ephemeral", bridge: vb, mtu: fabricTestMTU}
		ephemeralMAC := macAddr{0x02, 0x00, 0x00, 0x01, byte(i >> 8), byte(i)}
		vb.addPort(ephemeral)
		vb.learnMAC(ephemeralMAC, ephemeral)
		vb.setGatewayConfig([]netip.Prefix{netip.MustParsePrefix("172.25.0.1/16")}, i%2 == 0)
		vb.gate.SetMTU(uint32(1500 + (i % 64)))
		vb.gate.Attach(noopDispatcher{})
		if got := vb.lookupFDB(ephemeralMAC); got != ephemeral {
			t.Fatalf("lookupFDB(ephemeralMAC) = %v, want %v", got, ephemeral)
		}
		vb.removePort(ephemeral)
		if got := vb.lookupFDB(ephemeralMAC); got != nil {
			t.Fatalf("removed port MAC lingered in FDB: %v", got)
		}
	}
	close(stop)
	wg.Wait()
}

func BenchmarkVirtualBridgeHandlePortFrameGateway(b *testing.B) {
	vb := newVirtualBridge("br-bench", fabricTestMTU)
	vb.gate.Attach(noopDispatcher{})
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: fabricTestMTU}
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
	vb := newVirtualBridge("br-bench", fabricTestMTU)
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: fabricTestMTU}
	dstPort := &fabricPort{host: "veth-b-host", peer: "veth-b", bridge: vb, mtu: fabricTestMTU}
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

func BenchmarkVirtualBridgeFDBLookupParallel(b *testing.B) {
	vb := newVirtualBridge("br-bench", fabricTestMTU)
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: fabricTestMTU}
	dstPort := &fabricPort{host: "veth-b-host", peer: "veth-b", bridge: vb, mtu: fabricTestMTU}
	vb.addPort(srcPort)
	vb.addPort(dstPort)

	srcMAC := macAddr{0x02, 0x00, 0x00, 0x00, 0x00, 0x0a}
	dstMAC := macAddr{0x02, 0x00, 0x00, 0x00, 0x00, 0x0b}
	vb.learnMAC(srcMAC, srcPort)
	vb.learnMAC(dstMAC, dstPort)

	b.ReportAllocs()
	b.ResetTimer()
	b.RunParallel(func(pb *testing.PB) {
		for pb.Next() {
			vb.learnMAC(srcMAC, srcPort)
			if vb.lookupFDB(dstMAC) != dstPort {
				b.Error("FDB miss")
			}
		}
	})
}

func BenchmarkVirtualBridgeHandlePortFrameGatewayParallel(b *testing.B) {
	vb := newVirtualBridge("br-bench", fabricTestMTU)
	vb.gate.Attach(noopDispatcher{})
	srcPort := &fabricPort{host: "veth-a-host", peer: "veth-a", bridge: vb, mtu: fabricTestMTU}
	vb.addPort(srcPort)

	frame := make([]byte, header.EthernetMinimumSize+header.IPv4MinimumSize)
	header.Ethernet(frame).Encode(&header.EthernetFields{
		SrcAddr: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x0a"),
		DstAddr: vb.gate.LinkAddress(),
		Type:    header.IPv4ProtocolNumber,
	})
	hdr := abi.FrameHeader{FrameLen: uint32(len(frame))}
	vb.handlePortFrame(srcPort, hdr, frame)

	b.ReportAllocs()
	b.ResetTimer()
	b.RunParallel(func(pb *testing.PB) {
		for pb.Next() {
			vb.handlePortFrame(srcPort, hdr, frame)
		}
	})
}
