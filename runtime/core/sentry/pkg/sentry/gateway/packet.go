//go:build linux || android

package gateway

import (
	"bytes"
	"net/netip"

	"gvisor.dev/gvisor/pkg/buffer"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/checksum"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// writeToGuest 以 src 为源经 nic（0 时按路由表选口）向 guest 的 dst 发出一个
// 传输层报文：hdr 是已填好端口或类型的首部，网关栈的 IP 层负责邻居解析与分片。
func (g *Gateway) writeToGuest(nic tcpip.NICID, src, dst netip.Addr, protocol tcpip.TransportProtocolNumber, ttl uint8, hdr, payload []byte) {
	route, err := g.stack.FindRoute(nic, src, dst, familyOf(dst).protocol, false)
	if err != nil {
		log.Debugf("gateway: 到 guest 的路由 %v→%v (nic %d): %v", src, dst, nic, err)
		return
	}
	defer route.Release()
	pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{
		ReserveHeaderBytes: int(route.MaxHeaderLength()) + len(hdr),
		Payload:            buffer.MakeWithData(payload),
	})
	defer pkt.DecRef()
	pkt.TransportProtocolNumber = protocol
	transport := pkt.TransportHeader().Push(len(hdr))
	copy(transport, hdr)
	switch protocol {
	case header.ICMPv4ProtocolNumber:
		icmp := header.ICMPv4(transport)
		icmp.SetChecksum(0)
		icmp.SetChecksum(header.ICMPv4Checksum(icmp, pkt.Data().Checksum()))
	case header.ICMPv6ProtocolNumber:
		icmp := header.ICMPv6(transport)
		icmp.SetChecksum(header.ICMPv6Checksum(header.ICMPv6ChecksumParams{
			Header: icmp, Src: src, Dst: dst, PayloadCsum: pkt.Data().Checksum(), PayloadLen: pkt.Data().Size(),
		}))
	case header.UDPProtocolNumber:
		if route.RequiresTXTransportChecksum() {
			udp := header.UDP(transport)
			sum := header.PseudoHeaderChecksum(protocol, src, dst, udp.Length())
			sum = checksum.Combine(sum, pkt.Data().Checksum())
			// RFC 768：算得 0 时发送全 1，0 表示没有校验和。
			if value := ^udp.CalculateChecksum(sum); value != 0 {
				udp.SetChecksum(value)
			} else {
				udp.SetChecksum(0xffff)
			}
		}
	}
	params := stack.NetworkHeaderParams{Protocol: protocol, TTL: ttl, TOS: stack.DefaultTOS}
	if err := route.WritePacket(params, pkt); err != nil {
		log.Debugf("gateway: 向 guest 发送 %v→%v: %v", src, dst, err)
	}
}

var (
	icmpv4Codes = [...]header.ICMPv4Code{
		networkUnreachable: header.ICMPv4NetUnreachable,
		hostUnreachable:    header.ICMPv4HostUnreachable,
		prohibited:         header.ICMPv4AdminProhibited,
	}
	// RFC 4443 3.1；Linux 把它们分别报告为 ENETUNREACH、EHOSTUNREACH 与 EACCES。
	icmpv6Codes = [...]header.ICMPv6Code{
		networkUnreachable: header.ICMPv6NetworkUnreachable,
		hostUnreachable:    header.ICMPv6AddressUnreachable,
		prohibited:         header.ICMPv6Prohibited,
	}
)

// sendUnreachable 以入口网桥的路由器地址向 guest 报告 quoted 引用的包不可达。
func (g *Gateway) sendUnreachable(nic tcpip.NICID, reason unreachable, quoted []byte) {
	if header.IPVersion(quoted) == header.IPv6Version {
		message := header.ICMPv6(make([]byte, header.ICMPv6DstUnreachableMinimumSize))
		message.SetType(header.ICMPv6DstUnreachable)
		message.SetCode(icmpv6Codes[reason])
		g.writeToGuest(nic, g.routerAddr(nic, true), header.IPv6(quoted).SourceAddress(), header.ICMPv6ProtocolNumber, defaultTTL, message, quoted)
		return
	}
	message := header.ICMPv4(make([]byte, header.ICMPv4MinimumSize))
	message.SetType(header.ICMPv4DstUnreachable)
	message.SetCode(icmpv4Codes[reason])
	g.writeToGuest(nic, g.routerAddr(nic, false), header.IPv4(quoted).SourceAddress(), header.ICMPv4ProtocolNumber, defaultTTL, message, quoted)
}

// quote 返回 ICMP 错误引用的原包：IPv4 引用 IP 头与其后 8 字节（RFC 792），
// IPv6 引用到 ICMPv6 错误不超过最小 MTU 为止（RFC 4443 2.4）。
func quote(pkt *stack.PacketBuffer) []byte {
	packet := stack.PayloadSince(pkt.NetworkHeader())
	defer packet.Release()
	limit := len(pkt.NetworkHeader().Slice()) + 8
	if pkt.NetworkProtocolNumber == header.IPv6ProtocolNumber {
		limit = header.IPv6MinimumMTU - header.IPv6MinimumSize - header.ICMPv6DstUnreachableMinimumSize
	}
	return bytes.Clone(packet.AsSlice()[:min(packet.Size(), limit)])
}

// quoteUDP 为批量发送（sendmmsg）中触发不可达错误的 UDP 报文构造最小 ICMP 引用载荷。
func quoteUDP(src netip.Addr, srcPort uint16, dst netip.AddrPort, payload []byte) []byte {
	udpLen := header.UDPMinimumSize + len(payload)
	if src.Is6() {
		limit := header.IPv6MinimumMTU - header.IPv6MinimumSize - header.ICMPv6DstUnreachableMinimumSize
		bodyLen := min(len(payload), max(limit-header.IPv6MinimumSize-header.UDPMinimumSize, 0))
		buf := make([]byte, header.IPv6MinimumSize+header.UDPMinimumSize+bodyLen)
		header.IPv6(buf).Encode(&header.IPv6Fields{
			PayloadLength:     uint16(min(udpLen, maxDatagram)),
			TransportProtocol: header.UDPProtocolNumber,
			HopLimit:          defaultTTL,
			SrcAddr:           src,
			DstAddr:           dst.Addr(),
		})
		header.UDP(buf[header.IPv6MinimumSize:]).Encode(&header.UDPFields{
			SrcPort: srcPort, DstPort: dst.Port(), Length: uint16(min(udpLen, maxDatagram)),
		})
		copy(buf[header.IPv6MinimumSize+header.UDPMinimumSize:], payload[:bodyLen])
		return buf
	}
	buf := make([]byte, header.IPv4MinimumSize+header.UDPMinimumSize)
	ip4 := header.IPv4(buf)
	ip4.Encode(&header.IPv4Fields{
		TotalLength: uint16(min(header.IPv4MinimumSize+udpLen, maxDatagram)),
		TTL:         defaultTTL,
		Protocol:    uint8(header.UDPProtocolNumber),
		SrcAddr:     src,
		DstAddr:     dst.Addr(),
	})
	ip4.SetChecksum(^ip4.CalculateChecksum())
	header.UDP(buf[header.IPv4MinimumSize:]).Encode(&header.UDPFields{
		SrcPort: srcPort, DstPort: dst.Port(), Length: uint16(min(udpLen, maxDatagram)),
	})
	return buf
}
