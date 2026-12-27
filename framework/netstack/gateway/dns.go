//go:build linux || android

package gateway

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"net/netip"
	"strconv"
	"strings"
	"time"

	"golang.org/x/net/dns/dnsmessage"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

const (
	// dnsConcurrency 限制同时在途的系统 DNS 查询数，超出时丢弃由 guest 重传。
	dnsConcurrency = 500
	// dnsUDPPayload 是 EDNS 应答的 UDP 上限，取 DNS Flag Day 2020 的建议值。
	dnsUDPPayload = 1232
	// dnsIdleTimeout 是 TCP 查询连接的空闲时限（RFC 7766 建议数秒）。
	dnsIdleTimeout = 10 * time.Second
	// dnsQueryTimeout 是单次上游查询超时，防止异常请求永久占满 dnsSlots。
	dnsQueryTimeout = 15 * time.Second
	// dnsHeaderSize 是 RFC 1035 DNS 报头固定字节数。
	dnsHeaderSize = 12
)

type dnsExchangeResult struct {
	wire      []byte
	rcode     dnsmessage.RCode
	truncated bool
}

type dnsExchangeFunc func(ctx context.Context, netHandle uint64, query []byte, question dnsmessage.Question) (dnsExchangeResult, error)

// ResolvConf 返回以网关 DNS 为服务器的 resolv.conf，与 slirp4netns 为
// RootlessKit 的网络命名空间写出的相同。
func ResolvConf() []byte {
	var b strings.Builder
	for _, f := range families {
		fmt.Fprintf(&b, "nameserver %v\n", f.dns)
	}
	return []byte(b.String())
}

// dnsServer 复用同一套 Android 解析与并发限流逻辑，供网关 netstack 端点、
// hostinet 本地回环 DNS 代理与 Docker 网桥上游透传共用。
type dnsServer struct {
	ctx        context.Context
	slots      chan struct{}
	spawn      func(func()) bool
	bindingFor func(netip.Addr) NetworkBinding
	exchange   dnsExchangeFunc
}

func (g *Gateway) dnsServer() dnsServer {
	return dnsServer{
		ctx:        g.ctx,
		slots:      g.dnsSlots,
		spawn:      g.spawn,
		bindingFor: g.bindingFor,
	}
}

// ServeDNSConn 在 2 字节长度前缀流连接上按显式 binding 与 UDP/TCP 截断语义应答查询，
// 供 Docker 自定义网桥 127.0.0.11 上游经 net.Pipe 复用网关 DNS 解析器。
func (g *Gateway) ServeDNSConn(conn net.Conn, udp bool, binding NetworkBinding) {
	srv := g.dnsServer()
	if !g.spawn(func() {
		srv.serveStreamWith(conn, udp, func() NetworkBinding { return binding })
	}) {
		_ = conn.Close()
	}
}

// serveDNS 在 10.0.2.3 与 fd00::3 的 53 端口上以 UDP 与 TCP 应答 guest 的
// 查询。Android 端经 NDK android_res_nsend 原包转发给 netd，支持全类型记录、
// Private DNS 与按容器指定的 net_handle_t 路由。
func (g *Gateway) serveDNS() error {
	srv := g.dnsServer()
	for _, f := range families {
		// 不绑定固定 NICID，使多网桥模式下经任意网桥 NIC 抵达的 DNS 查询都能命中。
		// UDP 查询直接由 handleUDP 按入口 pkt.NICID 回包，避免 bound UDP socket
		// 将回复固定在持有 DNS 地址的 loopback NIC（dns0）上而找不到容器网桥路由。
		address := tcpip.FullAddress{Addr: f.dns, Port: 53}
		listener, err := gonet.ListenTCP(g.stack, address, f.protocol)
		if err != nil {
			return fmt.Errorf("gateway: DNS TCP 端点 %v: %w", f.dns, err)
		}
		if !g.spawn(func() { srv.serveTCP(listener) }) {
			_ = listener.Close() // 网关关闭，连接未读写。
			return errClosing
		}
	}
	return nil
}

func (g *Gateway) handleDNSUDP(nic tcpip.NICID, id stack.TransportEndpointID, pkt *stack.PacketBuffer) {
	data := pkt.Data()
	payload, ok := data.PullUp(data.Size())
	if !ok {
		payload = data.AsRange().ToSlice()
	}
	select {
	case g.dnsSlots <- struct{}{}:
	default:
		limitedLog.Warningf("gateway: 在途 DNS 查询已达 %d，丢弃 %v 的查询", dnsConcurrency, id.Remote)
		return
	}
	query := bytes.Clone(payload)
	srv := g.dnsServer()
	if !g.spawn(func() {
		defer func() { <-g.dnsSlots }()
		reply := srv.answer(query, true, id.Remote.Addr())
		if reply == nil {
			return
		}
		var hdr [header.UDPMinimumSize]byte
		header.UDP(hdr[:]).Encode(&header.UDPFields{
			SrcPort: id.Local.Port(), DstPort: id.Remote.Port(),
			Length: uint16(header.UDPMinimumSize + len(reply)),
		})
		g.writeToGuest(nic, id.Local.Addr(), id.Remote.Addr(), header.UDPProtocolNumber, defaultTTL, hdr[:], reply)
	}) {
		<-g.dnsSlots
	}
}

func (d dnsServer) lookupBinding(src netip.Addr) NetworkBinding {
	if d.bindingFor == nil {
		return NetworkBinding{}
	}
	return d.bindingFor(src)
}

func (d dnsServer) serveUDP(conn net.PacketConn) {
	defer func() { _ = conn.Close() }()
	buf := make([]byte, maxDatagram)
	for {
		size, from, err := conn.ReadFrom(buf)
		if err != nil {
			return // Close 中止了端点。
		}
		select {
		case d.slots <- struct{}{}:
		default:
			limitedLog.Warningf("gateway: 在途 DNS 查询已达 %d，丢弃 %v 的查询", dnsConcurrency, from)
			continue
		}
		query := bytes.Clone(buf[:size])
		src := addrFromNetAddr(from)
		if !d.spawn(func() {
			defer func() { <-d.slots }()
			if reply := d.answer(query, true, src); reply != nil {
				if _, err := conn.WriteTo(reply, from); err != nil {
					log.Debugf("gateway: DNS 应答 %v: %v", from, err)
				}
			}
		}) {
			<-d.slots
			return
		}
	}
}

func (d dnsServer) serveTCP(listener net.Listener) {
	defer func() { _ = listener.Close() }()
	for {
		conn, err := listener.Accept()
		if err != nil {
			return // Close 中止了端点。
		}
		if !d.spawn(func() { d.serveStream(conn) }) {
			_ = conn.Close() // 网关关闭，连接未读写。
			return
		}
	}
}

// serveStream 依次应答一条 TCP 连接上带 2 字节长度前缀的查询（RFC 1035 4.2.2）。
func (d dnsServer) serveStream(conn net.Conn) {
	src := addrFromNetAddr(conn.RemoteAddr())
	d.serveStreamWith(conn, false, func() NetworkBinding { return d.lookupBinding(src) })
}

func (d dnsServer) serveStreamWith(conn net.Conn, udp bool, bindingFn func() NetworkBinding) {
	defer func() { _ = conn.Close() }()
	stop := context.AfterFunc(d.ctx, func() { _ = conn.Close() })
	defer stop()
	var length [2]byte
	for {
		if conn.SetReadDeadline(time.Now().Add(dnsIdleTimeout)) != nil {
			return
		}
		if _, err := io.ReadFull(conn, length[:]); err != nil {
			return
		}
		query := make([]byte, binary.BigEndian.Uint16(length[:]))
		if _, err := io.ReadFull(conn, query); err != nil {
			return
		}
		select {
		case d.slots <- struct{}{}:
		case <-d.ctx.Done():
			return
		}
		reply := d.answerWithBinding(query, udp, bindingFn())
		<-d.slots
		if reply == nil {
			return
		}
		framed := binary.BigEndian.AppendUint16(make([]byte, 0, 2+len(reply)), uint16(len(reply)))
		if _, err := conn.Write(append(framed, reply...)); err != nil {
			return
		}
	}
}

// answer 返回 query 的应答；连首部都无法解析或 query 本身是应答时返回 nil。
func (d dnsServer) answer(query []byte, udp bool, src netip.Addr) []byte {
	return d.answerWithBinding(query, udp, d.lookupBinding(src))
}

func (d dnsServer) answerWithBinding(query []byte, udp bool, binding NetworkBinding) []byte {
	var parser dnsmessage.Parser
	h, err := parser.Start(query)
	if err != nil || h.Response {
		return nil
	}
	reply := dnsmessage.Message{Header: dnsmessage.Header{
		ID: h.ID, Response: true, OpCode: h.OpCode,
		RecursionDesired: h.RecursionDesired, RecursionAvailable: true,
	}}
	question, err := parser.Question()
	if err == nil {
		reply.Questions = []dnsmessage.Question{question}
		if _, err = parser.Question(); errors.Is(err, dnsmessage.ErrSectionDone) {
			err = nil
		} else if err == nil {
			err = errors.New("多于一个问题")
		}
	}
	limit, edns := 512, false
	if err == nil {
		limit, edns, err = requestLimit(&parser)
	}
	if !udp {
		limit = 0xffff
	}
	switch {
	case err != nil:
		reply.RCode = dnsmessage.RCodeFormatError
		return packReply(reply, question, edns, limit)
	case h.OpCode != 0 || question.Class != dnsmessage.ClassINET:
		reply.RCode = dnsmessage.RCodeNotImplemented
		return packReply(reply, question, edns, limit)
	}
	if answers, ok := answerLocal(question); ok {
		reply.Answers = answers
		reply.RCode = dnsmessage.RCodeSuccess
		return packReply(reply, question, edns, limit)
	}
	if binding.Pinned && binding.Handle == 0 {
		// Fail-closed：已绑定但目标网络暂不可用，绝不传入 NETWORK_UNSPECIFIED(0) 泄漏到默认网络。
		reply.RCode = dnsmessage.RCodeServerFailure
		return packReply(reply, question, edns, limit)
	}
	return d.exchangeUpstream(query, question, binding, reply, edns, udp, limit)
}

func (d dnsServer) exchangeUpstream(
	query []byte,
	question dnsmessage.Question,
	binding NetworkBinding,
	reply dnsmessage.Message,
	edns bool,
	udp bool,
	limit int,
) []byte {
	queryCtx, cancel := context.WithTimeout(d.ctx, dnsQueryTimeout)
	defer cancel()
	exchange := d.exchange
	if exchange == nil {
		exchange = exchangeSystemDNS
	}
	res, err := exchange(queryCtx, binding.Handle, query, question)
	if err != nil {
		if errors.Is(err, unix.EMSGSIZE) {
			reply.RCode = dnsmessage.RCodeFormatError
		} else {
			log.Debugf("gateway: DNS 上游 %v (net=%d): %v", question.Name, binding.Handle, err)
			reply.RCode = dnsmessage.RCodeServerFailure
		}
		return packReply(reply, question, edns, limit)
	}
	if res.truncated {
		if udp {
			reply.Truncated = true
			if res.rcode <= 15 {
				reply.RCode = res.rcode
			}
		} else {
			reply.RCode = dnsmessage.RCodeServerFailure
		}
		return packReply(reply, question, edns, limit)
	}
	if len(res.wire) < dnsHeaderSize {
		if res.rcode >= dnsmessage.RCodeFormatError && res.rcode <= 15 {
			reply.RCode = res.rcode
		} else {
			reply.RCode = dnsmessage.RCodeServerFailure
		}
		return packReply(reply, question, edns, limit)
	}
	wire := bytes.Clone(res.wire)
	binary.BigEndian.PutUint16(wire[0:2], reply.ID)
	if len(wire) <= limit {
		return wire
	}
	if udp {
		reply.RCode = dnsmessage.RCode(wire[3] & 0x0f)
		reply.Truncated = true
		return packReply(reply, question, edns, limit)
	}
	reply.RCode = dnsmessage.RCodeServerFailure
	return packReply(reply, question, edns, limit)
}

func packReply(reply dnsmessage.Message, question dnsmessage.Question, edns bool, limit int) []byte {
	if edns {
		// OPT 的 Class 是本端的 UDP 负载上限；TTL 中的扩展 RCODE、版本与标志均为 0（RFC 6891）。
		reply.Additionals = []dnsmessage.Resource{{
			Header: dnsmessage.ResourceHeader{Name: dnsmessage.MustNewName("."), Type: dnsmessage.TypeOPT, Class: dnsUDPPayload},
			Body:   &dnsmessage.OPTResource{},
		}}
	}
	packed, err := reply.Pack()
	if err == nil && len(packed) > limit {
		reply.Truncated = true
		reply.Answers = nil
		packed, err = reply.Pack()
	}
	if err != nil {
		log.Warningf("gateway: 编码 DNS 应答 %v: %v", question, err)
		return nil
	}
	return packed
}

// answerLocal 按 RFC 6761 §6.3 本地应答 localhost. / *.localhost. 与回环反向 PTR，
// 避免经 Android netd 往外查询或断网 fail-closed 时影响本机回环解析。
func answerLocal(question dnsmessage.Question) ([]dnsmessage.Resource, bool) {
	name := question.Name.String()
	header := dnsmessage.ResourceHeader{Name: question.Name, Class: dnsmessage.ClassINET}
	if isLocalhostName(name) {
		switch question.Type {
		case dnsmessage.TypeA:
			return []dnsmessage.Resource{{Header: header, Body: &dnsmessage.AResource{A: [4]byte{127, 0, 0, 1}}}}, true
		case dnsmessage.TypeAAAA:
			return []dnsmessage.Resource{{Header: header, Body: &dnsmessage.AAAAResource{AAAA: [16]byte{15: 1}}}}, true
		default:
			return nil, true
		}
	}
	if question.Type == dnsmessage.TypePTR {
		if addr, ok := reverseAddress(name); ok && addr.IsLoopback() {
			return []dnsmessage.Resource{{
				Header: header,
				Body:   &dnsmessage.PTRResource{PTR: dnsmessage.MustNewName("localhost.")},
			}}, true
		}
	}
	return nil, false
}

func isLocalhostName(name string) bool {
	lower := strings.ToLower(strings.TrimSuffix(name, "."))
	return lower == "localhost" || strings.HasSuffix(lower, ".localhost")
}

// requestLimit 读取查询的 EDNS OPT 记录，返回 UDP 应答的大小上限。
func requestLimit(parser *dnsmessage.Parser) (int, bool, error) {
	if err := parser.SkipAllAnswers(); err != nil {
		return 0, false, err
	}
	if err := parser.SkipAllAuthorities(); err != nil {
		return 0, false, err
	}
	limit, edns := 512, false
	for {
		h, err := parser.AdditionalHeader()
		if errors.Is(err, dnsmessage.ErrSectionDone) {
			return limit, edns, nil
		}
		if err != nil {
			return 0, false, err
		}
		if h.Type == dnsmessage.TypeOPT {
			// OPT 记录的 Class 字段是请求方的 UDP 负载上限。
			limit, edns = min(max(int(h.Class), 512), dnsUDPPayload), true
		}
		if err := parser.SkipAdditional(); err != nil {
			return 0, false, err
		}
	}
}

func addrFromNetAddr(addr net.Addr) netip.Addr {
	switch a := addr.(type) {
	case *net.UDPAddr:
		return a.AddrPort().Addr().Unmap()
	case *net.TCPAddr:
		return a.AddrPort().Addr().Unmap()
	}
	return netip.Addr{}
}

// reverseAddress 解析 in-addr.arpa 与 ip6.arpa 下的完整反向名称。
func reverseAddress(name string) (netip.Addr, bool) {
	name = strings.ToLower(strings.TrimSuffix(name, "."))
	if digits, ok := strings.CutSuffix(name, ".in-addr.arpa"); ok {
		labels := strings.Split(digits, ".")
		if len(labels) != 4 {
			return netip.Addr{}, false
		}
		var address [4]byte
		for i, label := range labels {
			value, err := strconv.ParseUint(label, 10, 8)
			if err != nil {
				return netip.Addr{}, false
			}
			address[3-i] = byte(value)
		}
		return netip.AddrFrom4(address), true
	}
	if nibbles, ok := strings.CutSuffix(name, ".ip6.arpa"); ok {
		labels := strings.Split(nibbles, ".")
		if len(labels) != 32 {
			return netip.Addr{}, false
		}
		var address [16]byte
		for i, label := range labels {
			value, err := strconv.ParseUint(label, 16, 4)
			if err != nil || len(label) != 1 {
				return netip.Addr{}, false
			}
			address[15-i/2] |= byte(value) << (4 * (i % 2))
		}
		return netip.AddrFrom16(address), true
	}
	return netip.Addr{}, false
}
