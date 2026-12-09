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

// writeToGuest 以 src 为源经 eth0 向 guest 的 dst 发出一个传输层报文：
// hdr 是已填好端口或类型的首部，校验和在组装后计算。网关栈的 IP 层负责
// 邻居解析与分片。
func (g *Gateway) writeToGuest(src, dst netip.Addr, protocol tcpip.TransportProtocolNumber, ttl uint8, hdr, payload []byte) {
	route, err := g.stack.FindRoute(gatewayNIC, src, dst, familyOf(dst).protocol, false)
	if err != nil {
		log.Debugf("gateway: 到 guest 的路由 %v→%v: %v", src, dst, err)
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

// sendUnreachable 以路由器地址向 guest 报告 quoted 引用的包不可达。
func (g *Gateway) sendUnreachable(reason unreachable, quoted []byte) {
	if header.IPVersion(quoted) == header.IPv6Version {
		message := header.ICMPv6(make([]byte, header.ICMPv6DstUnreachableMinimumSize))
		message.SetType(header.ICMPv6DstUnreachable)
		message.SetCode(icmpv6Codes[reason])
		g.writeToGuest(ipv6Family.router, header.IPv6(quoted).SourceAddress(), header.ICMPv6ProtocolNumber, defaultTTL, message, quoted)
		return
	}
	message := header.ICMPv4(make([]byte, header.ICMPv4MinimumSize))
	message.SetType(header.ICMPv4DstUnreachable)
	message.SetCode(icmpv4Codes[reason])
	g.writeToGuest(ipv4Family.router, header.IPv4(quoted).SourceAddress(), header.ICMPv4ProtocolNumber, defaultTTL, message, quoted)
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
