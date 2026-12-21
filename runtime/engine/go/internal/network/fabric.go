//go:build linux || android

package network

import (
	"maps"
	"net/netip"
	"sync"
	"sync/atomic"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

var (
	gatewayDNSv4 = netip.AddrFrom4([4]byte{10, 0, 2, 3})
	gatewayDNSv6 = netip.MustParseAddr("fd00::3")
)

// bridgeRules configures isolation and external egress for a bridge network.
type bridgeRules struct {
	addresses  []netip.Prefix
	masquerade bool
	internal   bool
}

type macAddr [header.EthernetAddressSize]byte

// bridgeSnapshot holds an immutable copy-on-write view of bridge forwarding
// state so packet forwarding reads FDB, ports, and gateway IPs lock-free.
type bridgeSnapshot struct {
	fdb     map[macAddr]*fabricPort
	ports   []*fabricPort
	gateIPs map[netip.Addr]struct{}
}

// virtualBridge 是 engine 进程内的轻量二层虚拟交换机：同网桥容器间直接按
// FDB 将完整以太网帧（含 64 KiB GSO 超级帧）从源 memfd 拷入目的 memfd，
// 零中间层协议栈解析；发往网关 MAC 或广播/组播的帧直交唯一外部 gateway 栈。
type virtualBridge struct {
	name     string
	nic      tcpip.NICID
	gate     *bridgeGateLink
	gateMAC  macAddr
	rules    bridgeRules // protected by Host.mu
	internal atomic.Bool

	snap atomic.Pointer[bridgeSnapshot]

	mu    sync.Mutex // serializes snapshot updates and protects ports
	ports map[string]*fabricPort
}

func newVirtualBridge(name string, mtu uint32) *virtualBridge {
	gateLinkAddr := tcpip.GetRandMacAddr()
	var gateMAC macAddr
	copy(gateMAC[:], gateLinkAddr)
	vb := &virtualBridge{
		name:    name,
		gateMAC: gateMAC,
		ports:   make(map[string]*fabricPort),
	}
	vb.snap.Store(&bridgeSnapshot{})
	vb.gate = newBridgeGateLink(vb, mtu, gateLinkAddr)
	return vb
}

func (b *virtualBridge) setGatewayConfig(prefixes []netip.Prefix, internal bool) {
	b.internal.Store(internal)
	ips := make(map[netip.Addr]struct{}, len(prefixes)+2)
	if !internal {
		ips[gatewayDNSv4] = struct{}{}
		ips[gatewayDNSv6] = struct{}{}
	}
	for _, p := range prefixes {
		ips[p.Addr().Unmap()] = struct{}{}
	}
	b.mu.Lock()
	prev := b.snap.Load()
	b.snap.Store(&bridgeSnapshot{
		fdb:     prev.fdb,
		ports:   prev.ports,
		gateIPs: ips,
	})
	b.mu.Unlock()
}

func (b *virtualBridge) buildPortsLocked() []*fabricPort {
	if len(b.ports) == 0 {
		return nil
	}
	out := make([]*fabricPort, 0, len(b.ports))
	for _, p := range b.ports {
		out = append(out, p)
	}
	return out
}

func (b *virtualBridge) addPort(p *fabricPort) {
	b.mu.Lock()
	b.ports[p.host] = p
	prev := b.snap.Load()
	b.snap.Store(&bridgeSnapshot{
		fdb:     prev.fdb,
		ports:   b.buildPortsLocked(),
		gateIPs: prev.gateIPs,
	})
	b.mu.Unlock()
}

func (b *virtualBridge) removePort(p *fabricPort) {
	b.mu.Lock()
	delete(b.ports, p.host)
	prev := b.snap.Load()
	nextFDB := prev.fdb
	for _, owner := range prev.fdb {
		if owner == p {
			nextFDB = make(map[macAddr]*fabricPort, len(prev.fdb))
			for mac, port := range prev.fdb {
				if port != p {
					nextFDB[mac] = port
				}
			}
			break
		}
	}
	b.snap.Store(&bridgeSnapshot{
		fdb:     nextFDB,
		ports:   b.buildPortsLocked(),
		gateIPs: prev.gateIPs,
	})
	b.mu.Unlock()
}

func (b *virtualBridge) learnMAC(mac macAddr, p *fabricPort) {
	if b.snap.Load().fdb[mac] == p {
		return
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.ports[p.host] != p {
		return
	}
	prev := b.snap.Load()
	if prev.fdb[mac] == p {
		return
	}
	nextFDB := maps.Clone(prev.fdb)
	if nextFDB == nil {
		nextFDB = make(map[macAddr]*fabricPort, 1)
	}
	nextFDB[mac] = p
	b.snap.Store(&bridgeSnapshot{
		fdb:     nextFDB,
		ports:   prev.ports,
		gateIPs: prev.gateIPs,
	})
}

func (b *virtualBridge) handlePortFrame(src *fabricPort, hdr abi.FrameHeader, frame []byte) {
	if len(frame) < header.EthernetMinimumSize {
		return
	}
	dstMAC := macAddr(frame[0:header.EthernetAddressSize])
	srcMAC := macAddr(frame[header.EthernetAddressSize : 2*header.EthernetAddressSize])
	snap := b.snap.Load()
	if srcMAC[0]&1 == 0 && snap.fdb[srcMAC] != src {
		b.learnMAC(srcMAC, src)
		snap = b.snap.Load()
	}
	if dstMAC == b.gateMAC {
		b.gate.deliverFrame(hdr, frame)
		return
	}
	if dstMAC[0]&1 == 0 {
		if target := snap.fdb[dstMAC]; target != nil {
			if target != src {
				target.ch.SendFrameWait(hdr, frame)
			}
			return
		}
	}
	// Broadcast, multicast (ARP / IPv6 NDP), or unknown unicast: flood to peer
	// container ports on this bridge, and deliver to the gateway NIC unless it
	// is an ARP/NDP request targeting another host (gateway NIC enables
	// spoofing for outbound NAT, so unfiltered ARP/NDP would proxy-hijack
	// container IPs).
	if !isNeighborRequestForOther(frame, snap.gateIPs) {
		b.gate.deliverFrame(hdr, frame)
	}
	for _, other := range snap.ports {
		if other != src {
			other.ch.SendFrame(hdr, frame)
		}
	}
}

func isGatewayDNSFrame(frame []byte) bool {
	eth := header.Ethernet(frame)
	payload := frame[header.EthernetMinimumSize:]
	switch eth.Type() {
	case header.IPv4ProtocolNumber:
		return len(payload) >= header.IPv4MinimumSize && header.IPv4(payload).DestinationAddress() == gatewayDNSv4
	case header.IPv6ProtocolNumber:
		return len(payload) >= header.IPv6MinimumSize && header.IPv6(payload).DestinationAddress() == gatewayDNSv6
	}
	return false
}

func isNeighborRequestForOther(frame []byte, gateIPs map[netip.Addr]struct{}) bool {
	eth := header.Ethernet(frame)
	payload := frame[header.EthernetMinimumSize:]
	switch eth.Type() {
	case header.ARPProtocolNumber:
		arpHdr := header.ARP(payload)
		if arpHdr.IsValid() && arpHdr.Op() == header.ARPRequest {
			target := netip.AddrFrom4([4]byte(arpHdr.ProtocolAddressTarget()))
			_, ok := gateIPs[target]
			return !ok
		}
	case header.IPv6ProtocolNumber:
		if len(payload) >= header.IPv6MinimumSize+header.ICMPv6NeighborSolicitMinimumSize {
			v6 := header.IPv6(payload)
			if v6.NextHeader() == uint8(header.ICMPv6ProtocolNumber) {
				icmp6 := header.ICMPv6(payload[header.IPv6MinimumSize:])
				if icmp6.Type() == header.ICMPv6NeighborSolicit {
					ns := header.NDPNeighborSolicit(icmp6.MessageBody())
					_, ok := gateIPs[ns.TargetAddress().Unmap()]
					return !ok
				}
			}
		}
	}
	return false
}

// fabricPort attaches one container's netring Channel to a virtualBridge.
type fabricPort struct {
	host, peer string
	bridge     *virtualBridge
	mtu        uint32
	ch         *netring.Channel
	peerFDs    netring.RingFDs
	stopping   atomic.Bool
	wg         sync.WaitGroup
}

func (p *fabricPort) start() {
	p.wg.Add(1)
	go func() {
		defer p.wg.Done()
		for !p.stopping.Load() {
			_, ok := p.ch.RecvBatch(32, func(hdr abi.FrameHeader, frame []byte) {
				if p.stopping.Load() {
					return
				}
				p.bridge.handlePortFrame(p, hdr, frame)
			})
			if !ok {
				return
			}
		}
	}()
}

// beginStop detaches the port from its bridge and signals ring shutdown so
// waiting goroutines abort promptly without blocking under Host.mu.
func (p *fabricPort) beginStop() {
	p.stopping.Store(true)
	p.bridge.removePort(p)
	p.ch.Shutdown()
}

// finishStop waits for the port's RX goroutine to exit and releases ring FDs.
func (p *fabricPort) finishStop() {
	p.wg.Wait()
	p.ch.Release()
	netring.CloseFDs(p.peerFDs)
}

type gateLinkState struct {
	dispatcher stack.NetworkDispatcher
	addr       tcpip.LinkAddress
}

// bridgeGateLink is the single gateway stack's LinkEndpoint for a virtualBridge.
type bridgeGateLink struct {
	bridge *virtualBridge
	state  atomic.Pointer[gateLinkState]
	mtu    atomic.Uint32
	mu     sync.Mutex // serializes state updates
}

func newBridgeGateLink(bridge *virtualBridge, mtu uint32, addr tcpip.LinkAddress) *bridgeGateLink {
	g := &bridgeGateLink{bridge: bridge}
	g.mtu.Store(mtu)
	g.state.Store(&gateLinkState{addr: addr})
	return g
}

var (
	_ stack.LinkEndpoint = (*bridgeGateLink)(nil)
	_ stack.GSOEndpoint  = (*bridgeGateLink)(nil)
)

func (g *bridgeGateLink) Attach(dispatcher stack.NetworkDispatcher) {
	g.mu.Lock()
	prev := g.state.Load()
	g.state.Store(&gateLinkState{dispatcher: dispatcher, addr: prev.addr})
	g.mu.Unlock()
}

func (g *bridgeGateLink) IsAttached() bool {
	return g.state.Load().dispatcher != nil
}

func (g *bridgeGateLink) deliverFrame(hdr abi.FrameHeader, frame []byte) {
	st := g.state.Load()
	if st.dispatcher == nil || len(frame) < header.EthernetMinimumSize {
		return
	}
	// Gateway DNS listens on wildcard NIC=0 in g.stack, which demux matches
	// before defaultHandler policy hooks run; block internal bridges here.
	if g.bridge.internal.Load() && isGatewayDNSFrame(frame) {
		return
	}
	netring.DeliverEthernetFrame(st.dispatcher, st.addr, hdr, frame)
}

func (g *bridgeGateLink) WritePackets(pkts stack.PacketBufferList) (int, tcpip.Error) {
	snap := g.bridge.snap.Load()
	n := 0
	for _, pkt := range pkts.AsSlice() {
		linkHdr := pkt.LinkHeader().Slice()
		if len(linkHdr) < header.EthernetMinimumSize {
			continue
		}
		dstMAC := macAddr(linkHdr[0:header.EthernetAddressSize])
		if dstMAC[0]&1 == 0 {
			if target := snap.fdb[dstMAC]; target != nil {
				target.ch.SendPacketWait(pkt)
				n++
				continue
			}
		}
		for _, port := range snap.ports {
			port.ch.SendPacket(pkt)
		}
		n++
	}
	return n, nil
}

func (g *bridgeGateLink) MTU() uint32 {
	return g.mtu.Load()
}

func (g *bridgeGateLink) SetMTU(mtu uint32) {
	g.mtu.Store(mtu)
}

func (*bridgeGateLink) Capabilities() stack.LinkEndpointCapabilities {
	return stack.CapabilityResolutionRequired | stack.CapabilityTXChecksumOffload | stack.CapabilityRXChecksumOffload
}

func (*bridgeGateLink) MaxHeaderLength() uint16 { return header.EthernetMinimumSize }

func (g *bridgeGateLink) LinkAddress() tcpip.LinkAddress {
	return g.state.Load().addr
}

func (g *bridgeGateLink) SetLinkAddress(addr tcpip.LinkAddress) {
	g.mu.Lock()
	prev := g.state.Load()
	g.state.Store(&gateLinkState{dispatcher: prev.dispatcher, addr: addr})
	g.mu.Unlock()
}

func (*bridgeGateLink) ARPHardwareType() header.ARPHardwareType { return header.ARPHardwareEther }

func (*bridgeGateLink) AddHeader(pkt *stack.PacketBuffer) {
	eth := header.Ethernet(pkt.LinkHeader().Push(header.EthernetMinimumSize))
	eth.Encode(&header.EthernetFields{
		SrcAddr: pkt.EgressRoute.LocalLinkAddress,
		DstAddr: pkt.EgressRoute.RemoteLinkAddress,
		Type:    pkt.NetworkProtocolNumber,
	})
}

func (*bridgeGateLink) ParseHeader(pkt *stack.PacketBuffer) bool {
	_, ok := pkt.LinkHeader().Consume(header.EthernetMinimumSize)
	return ok
}

func (g *bridgeGateLink) Close()                { g.Attach(nil) }
func (*bridgeGateLink) Wait()                   {}
func (*bridgeGateLink) SetOnCloseAction(func()) {}
func (*bridgeGateLink) GSOMaxSize() uint32      { return abi.GSOMaxSize }
func (*bridgeGateLink) SupportedGSO() stack.SupportedGSO {
	return stack.HostGSOSupported
}
