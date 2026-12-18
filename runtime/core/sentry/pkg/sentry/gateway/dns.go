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
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
)

const (
	// dnsConcurrency 与 Go 对并发 cgo 解析的限制（net 包的 500 个线程）
	// 相同；更多的在途查询只会排队，超出时丢弃，由 guest 重发。
	dnsConcurrency = 500
	// dnsUDPPayload 是 EDNS 应答的 UDP 上限，取 DNS Flag Day 2020 的建议值。
	dnsUDPPayload = 1232
	// dnsIdleTimeout 是 TCP 查询连接的空闲时限（RFC 7766 建议数秒）。
	dnsIdleTimeout = 10 * time.Second
)

// ResolvConf 返回以网关 DNS 为服务器的 resolv.conf，与 slirp4netns 为
// RootlessKit 的网络命名空间写出的相同。
func ResolvConf() []byte {
	var b strings.Builder
	for _, f := range families {
		fmt.Fprintf(&b, "nameserver %v\n", f.dns)
	}
	return []byte(b.String())
}

// dnsServer 复用同一套 Android 解析与并发限流逻辑，供网关 netstack 端点与
// hostinet 本地回环 DNS 代理共用。
type dnsServer struct {
	ctx   context.Context
	slots chan struct{}
	spawn func(func()) bool
}

func (g *Gateway) dnsServer() dnsServer {
	return dnsServer{ctx: g.ctx, slots: g.dnsSlots, spawn: g.spawn}
}

// serveDNS 在 10.0.2.3 与 fd00::3 的 53 端口上以 UDP 与 TCP 应答 guest 的
// 查询。Android 的 getaddrinfo/getnameinfo 经 netd 解析，系统的私有 DNS 与
// VPN 设置照常生效；它们只提供地址与反向名称，因此只回答 A、AAAA 与 PTR。
func (g *Gateway) serveDNS() error {
	srv := g.dnsServer()
	for _, f := range families {
		// 不绑定固定 NICID，使多网桥模式下经任意网桥 NIC 抵达的 DNS 查询都能命中。
		address := tcpip.FullAddress{Addr: f.dns, Port: 53}
		conn, err := gonet.DialUDP(g.stack, &address, nil, f.protocol)
		if err != nil {
			return fmt.Errorf("gateway: DNS UDP 端点 %v: %w", f.dns, err)
		}
		listener, err := gonet.ListenTCP(g.stack, address, f.protocol)
		if err != nil {
			_ = conn.Close() // 尚未使用的端点。
			return fmt.Errorf("gateway: DNS TCP 端点 %v: %w", f.dns, err)
		}
		if !g.spawn(func() { srv.serveUDP(conn) }) || !g.spawn(func() { srv.serveTCP(listener) }) {
			_ = conn.Close()
			_ = listener.Close()
			return errClosing
		}
	}
	return nil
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
		if !d.spawn(func() {
			defer func() { <-d.slots }()
			if reply := d.answer(query, true); reply != nil {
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

// serveStream 依次应答一条连接上带 2 字节长度前缀的查询（RFC 1035 4.2.2）。
func (d dnsServer) serveStream(conn net.Conn) {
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
		reply := d.answer(query, false)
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
func (d dnsServer) answer(query []byte, udp bool) []byte {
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
	switch {
	case err != nil:
		reply.RCode = dnsmessage.RCodeFormatError
	case h.OpCode != 0 || question.Class != dnsmessage.ClassINET:
		reply.RCode = dnsmessage.RCodeNotImplemented
	default:
		reply.Answers, reply.RCode = d.resolve(question)
	}
	if edns {
		// OPT 的 Class 是本端的 UDP 负载上限；TTL 中的扩展 RCODE、版本与
		// 标志均为 0（RFC 6891）。
		reply.Additionals = []dnsmessage.Resource{{
			Header: dnsmessage.ResourceHeader{Name: dnsmessage.MustNewName("."), Type: dnsmessage.TypeOPT, Class: dnsUDPPayload},
			Body:   &dnsmessage.OPTResource{},
		}}
	}
	if !udp {
		limit = 0xffff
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

func (d dnsServer) resolve(question dnsmessage.Question) ([]dnsmessage.Resource, dnsmessage.RCode) {
	name := question.Name.String()
	answer := dnsmessage.ResourceHeader{Name: question.Name, Class: dnsmessage.ClassINET}
	switch question.Type {
	case dnsmessage.TypeA, dnsmessage.TypeAAAA:
		// 一次查询两族地址：名字存在但没有所问地址族时回 NOERROR 空答案；
		// 回 NXDOMAIN 会让 musl 等解析器连另一族的结果也丢弃。去掉结尾的
		// 点，Android 的 hosts 文件按不带点的名字匹配。
		addresses, err := net.DefaultResolver.LookupNetIP(d.ctx, "ip", strings.TrimSuffix(name, "."))
		if err != nil {
			return nil, resolveError(name, err)
		}
		var answers []dnsmessage.Resource
		for _, address := range addresses {
			address = address.Unmap()
			switch {
			case question.Type == dnsmessage.TypeA && address.Is4():
				answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.AResource{A: address.As4()}})
			case question.Type == dnsmessage.TypeAAAA && address.Is6():
				answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.AAAAResource{AAAA: address.As16()}})
			}
		}
		return answers, dnsmessage.RCodeSuccess
	case dnsmessage.TypePTR:
		address, ok := reverseAddress(name)
		if !ok {
			return nil, dnsmessage.RCodeNameError
		}
		names, err := net.DefaultResolver.LookupAddr(d.ctx, address.String())
		if err != nil {
			return nil, resolveError(name, err)
		}
		var answers []dnsmessage.Resource
		for _, host := range names {
			target, err := dnsmessage.NewName(strings.TrimSuffix(host, ".") + ".")
			if err != nil {
				continue
			}
			answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.PTRResource{PTR: target}})
		}
		return answers, dnsmessage.RCodeSuccess
	}
	return nil, dnsmessage.RCodeNotImplemented
}

func resolveError(name string, err error) dnsmessage.RCode {
	var dnsErr *net.DNSError
	if errors.As(err, &dnsErr) && dnsErr.IsNotFound {
		return dnsmessage.RCodeNameError
	}
	log.Debugf("gateway: 解析 %s: %v", name, err)
	return dnsmessage.RCodeServerFailure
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
