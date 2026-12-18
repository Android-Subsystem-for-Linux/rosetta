//go:build linux || android

package network

import (
	"net/netip"
	"sync"
	"sync/atomic"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/netring"
	"gvisor.dev/gvisor/pkg/buffer"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// virtualBridge 是 engine 进程内的轻量二层虚拟交换机：同网桥容器间直接按
// FDB 将完整以太网帧（含 64 KiB GSO 超级帧）从源 memfd 拷入目的 memfd，
// 零中间层协议栈解析；发往网关 MAC 或广播/组播的帧直交唯一外部 gateway 栈。
type virtualBridge struct {
	name     string
	nic      tcpip.NICID
	gate     *bridgeGateLink
	gateMAC  tcpip.LinkAddress
	rules    bridgeRules // protected by Host.mu
	internal atomic.Bool

	mu      sync.RWMutex
	ports   map[string]*fabricPort
	fdb     map[tcpip.LinkAddress]*fabricPort
	gateIPs map[netip.Addr]struct{}
}

func newVirtualBridge(name string, mtu uint32) *virtualBridge {
	gateMAC := tcpip.GetRandMacAddr()
	vb := &virtualBridge{
		name:    name,
		gateMAC: gateMAC,
		ports:   make(map[string]*fabricPort),
		fdb:     make(map[tcpip.LinkAddress]*fabricPort),
		gateIPs: make(map[netip.Addr]struct{}),
	}
	vb.gate = &bridgeGateLink{bridge: vb, mtu: mtu, addr: gateMAC}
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
	b.gateIPs = ips
	b.mu.Unlock()
}

func (b *virtualBridge) isGatewayIP(addr netip.Addr) bool {
	addr = addr.Unmap()
	b.mu.RLock()
	_, ok := b.gateIPs[addr]
	b.mu.RUnlock()
	return ok
}

func (b *virtualBridge) addPort(p *fabricPort) {
	b.mu.Lock()
	b.ports[p.host] = p
	b.mu.Unlock()
}

func (b *virtualBridge) removePort(p *fabricPort) {
	b.mu.Lock()
	delete(b.ports, p.host)
	for mac, owner := range b.fdb {
		if owner == p {
			delete(b.fdb, mac)
		}
	}
	b.mu.Unlock()
}

func (b *virtualBridge) lookupFDB(mac tcpip.LinkAddress) *fabricPort {
	b.mu.RLock()
	p := b.fdb[mac]
	b.mu.RUnlock()
	return p
}

func (b *virtualBridge) learnMAC(mac tcpip.LinkAddress, p *fabricPort) {
	b.mu.RLock()
	cur := b.fdb[mac]
	b.mu.RUnlock()
	if cur == p {
		return
	}
	b.mu.Lock()
	if b.ports[p.host] == p {
		b.fdb[mac] = p
	}
	b.mu.Unlock()
}

func (b *virtualBridge) snapshotPorts(exclude *fabricPort) []*fabricPort {
	b.mu.RLock()
	out := make([]*fabricPort, 0, len(b.ports))
	for _, p := range b.ports {
		if p != exclude {
			out = append(out, p)
		}
	}
	b.mu.RUnlock()
	return out
}

func (b *virtualBridge) handlePortFrame(src *fabricPort, hdr abi.FrameHeader, frame []byte) {
	if len(frame) < header.EthernetMinimumSize {
		return
	}
	eth := header.Ethernet(frame)
	srcMAC := eth.SourceAddress()
	dstMAC := eth.DestinationAddress()
	if len(srcMAC) == header.EthernetAddressSize && srcMAC[0]&1 == 0 {
		b.learnMAC(srcMAC, src)
	}
	if dstMAC == b.gateMAC {
		b.gate.deliverFrame(hdr, frame)
		return
	}
	if len(dstMAC) == header.EthernetAddressSize && dstMAC[0]&1 == 0 {
		if target := b.lookupFDB(dstMAC); target != nil {
			if target != src {
				target.sendFrameWait(hdr, frame)
			}
			return
		}
	}
	// Broadcast, multicast (ARP / IPv6 NDP), or unknown unicast: flood to peer
	// container ports on this bridge, and deliver to the gateway NIC unless it
	// is an ARP/NDP request targeting another host (gateway NIC enables
	// spoofing for outbound NAT, so unfiltered ARP/NDP would proxy-hijack
	// container IPs).
	if !isNeighborRequestForOther(frame, b.isGatewayIP) {
		b.gate.deliverFrame(hdr, frame)
	}
	for _, other := range b.snapshotPorts(src) {
		other.sendFrame(hdr, frame)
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

func isNeighborRequestForOther(frame []byte, isLocal func(netip.Addr) bool) bool {
	eth := header.Ethernet(frame)
	payload := frame[header.EthernetMinimumSize:]
	switch eth.Type() {
	case header.ARPProtocolNumber:
		arpHdr := header.ARP(payload)
		if arpHdr.IsValid() && arpHdr.Op() == header.ARPRequest {
			target := netip.AddrFrom4([4]byte(arpHdr.ProtocolAddressTarget()))
			return !isLocal(target)
		}
	case header.IPv6ProtocolNumber:
		if len(payload) >= header.IPv6MinimumSize+header.ICMPv6NeighborSolicitMinimumSize {
			v6 := header.IPv6(payload)
			if v6.NextHeader() == uint8(header.ICMPv6ProtocolNumber) {
				icmp6 := header.ICMPv6(payload[header.IPv6MinimumSize:])
				if icmp6.Type() == header.ICMPv6NeighborSolicit {
					ns := header.NDPNeighborSolicit(icmp6.MessageBody())
					return !isLocal(ns.TargetAddress())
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
	txPackets  atomic.Uint64
	wg         sync.WaitGroup
}

func (p *fabricPort) start() {
	p.wg.Add(1)
	go func() {
		defer p.wg.Done()
		for {
			_, ok := p.ch.RecvBatch(32, func(hdr abi.FrameHeader, frame []byte) {
				p.bridge.handlePortFrame(p, hdr, frame)
			})
			if !ok {
				return
			}
		}
	}()
}

func (p *fabricPort) sendFrame(hdr abi.FrameHeader, frame []byte) {
	if p.ch.SendFrame(hdr, frame) {
		p.txPackets.Add(1)
	}
}

func (p *fabricPort) sendFrameWait(hdr abi.FrameHeader, frame []byte) {
	if p.ch.SendFrameWait(hdr, frame) {
		p.txPackets.Add(1)
	}
}

func (p *fabricPort) sendPacket(pkt *stack.PacketBuffer) {
	if p.ch.SendPacket(pkt) {
		p.txPackets.Add(1)
	}
}

func (p *fabricPort) sendPacketWait(pkt *stack.PacketBuffer) {
	if p.ch.SendPacketWait(pkt) {
		p.txPackets.Add(1)
	}
}

func (p *fabricPort) stop() {
	p.bridge.removePort(p)
	p.ch.Shutdown()
	p.wg.Wait()
	p.ch.Release()
	netring.CloseFDs(p.peerFDs)
}

// bridgeGateLink is the single gateway stack's LinkEndpoint for a virtualBridge.
type bridgeGateLink struct {
	bridge *virtualBridge

	mu         sync.RWMutex
	dispatcher stack.NetworkDispatcher
	mtu        uint32
	addr       tcpip.LinkAddress
}

var (
	_ stack.LinkEndpoint = (*bridgeGateLink)(nil)
	_ stack.GSOEndpoint  = (*bridgeGateLink)(nil)
)

func (g *bridgeGateLink) Attach(dispatcher stack.NetworkDispatcher) {
	g.mu.Lock()
	g.dispatcher = dispatcher
	g.mu.Unlock()
}

func (g *bridgeGateLink) IsAttached() bool {
	g.mu.RLock()
	defer g.mu.RUnlock()
	return g.dispatcher != nil
}

func (g *bridgeGateLink) deliverFrame(hdr abi.FrameHeader, frame []byte) {
	g.mu.RLock()
	d := g.dispatcher
	g.mu.RUnlock()
	if d == nil || len(frame) < header.EthernetMinimumSize {
		return
	}
	// Gateway DNS listens on wildcard NIC=0 in g.stack, which demux matches
	// before defaultHandler policy hooks run; block internal bridges here.
	if g.bridge.internal.Load() && isGatewayDNSFrame(frame) {
		return
	}
	view := buffer.NewViewWithData(frame)
	pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{
		Payload: buffer.MakeWithView(view),
	})
	if _, ok := pkt.LinkHeader().Consume(header.EthernetMinimumSize); !ok {
		pkt.DecRef()
		return
	}
	pkt.RXChecksumValidated = true
	if hdr.GSOSize > 0 {
		pkt.GROSegmentSize = hdr.GSOSize
	}
	eth := header.Ethernet(pkt.LinkHeader().Slice())
	dst := eth.DestinationAddress()
	switch {
	case dst == header.EthernetBroadcastAddress:
		pkt.PktType = tcpip.PacketBroadcast
	case header.IsMulticastEthernetAddress(dst):
		pkt.PktType = tcpip.PacketMulticast
	case dst == g.LinkAddress():
		pkt.PktType = tcpip.PacketHost
	default:
		pkt.PktType = tcpip.PacketOtherHost
	}
	d.DeliverNetworkPacket(eth.Type(), pkt)
	pkt.DecRef()
}

func (g *bridgeGateLink) WritePackets(pkts stack.PacketBufferList) (int, tcpip.Error) {
	n := 0
	for _, pkt := range pkts.AsSlice() {
		linkHdr := pkt.LinkHeader().Slice()
		if len(linkHdr) < header.EthernetMinimumSize {
			continue
		}
		dstMAC := header.Ethernet(linkHdr).DestinationAddress()
		if len(dstMAC) == header.EthernetAddressSize && dstMAC[0]&1 == 0 {
			if target := g.bridge.lookupFDB(dstMAC); target != nil {
				target.sendPacketWait(pkt)
				n++
				continue
			}
		}
		for _, port := range g.bridge.snapshotPorts(nil) {
			port.sendPacket(pkt)
		}
		n++
	}
	return n, nil
}

func (g *bridgeGateLink) MTU() uint32 {
	g.mu.RLock()
	defer g.mu.RUnlock()
	return g.mtu
}

func (g *bridgeGateLink) SetMTU(mtu uint32) {
	g.mu.Lock()
	g.mtu = mtu
	g.mu.Unlock()
}

func (*bridgeGateLink) Capabilities() stack.LinkEndpointCapabilities {
	return stack.CapabilityResolutionRequired | stack.CapabilityTXChecksumOffload | stack.CapabilityRXChecksumOffload
}

func (*bridgeGateLink) MaxHeaderLength() uint16 { return header.EthernetMinimumSize }

func (g *bridgeGateLink) LinkAddress() tcpip.LinkAddress {
	g.mu.RLock()
	defer g.mu.RUnlock()
	return g.addr
}

func (g *bridgeGateLink) SetLinkAddress(addr tcpip.LinkAddress) {
	g.mu.Lock()
	g.addr = addr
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
