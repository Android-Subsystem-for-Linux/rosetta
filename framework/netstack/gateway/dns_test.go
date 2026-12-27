//go:build linux || android

package gateway

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/netip"
	"strings"
	"testing"
	"time"

	"golang.org/x/net/dns/dnsmessage"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/atomicbitops"
)

func packDNSQuery(t *testing.T, id uint16, name string, qtype dnsmessage.Type, ednsSize uint16) []byte {
	t.Helper()
	msg := dnsmessage.Message{
		Header: dnsmessage.Header{ID: id, RecursionDesired: true},
		Questions: []dnsmessage.Question{{
			Name:  dnsmessage.MustNewName(name),
			Type:  qtype,
			Class: dnsmessage.ClassINET,
		}},
	}
	if ednsSize > 0 {
		msg.Additionals = []dnsmessage.Resource{{
			Header: dnsmessage.ResourceHeader{
				Name:  dnsmessage.MustNewName("."),
				Type:  dnsmessage.TypeOPT,
				Class: dnsmessage.Class(ednsSize),
			},
			Body: &dnsmessage.OPTResource{},
		}}
	}
	raw, err := msg.Pack()
	if err != nil {
		t.Fatalf("pack query: %v", err)
	}
	return raw
}

func TestDNSUpstreamFullRRAndIDAlignment(t *testing.T) {
	var gotHandle uint64
	srv := dnsServer{
		ctx: t.Context(),
		bindingFor: func(src netip.Addr) NetworkBinding {
			if src == netip.MustParseAddr("172.17.0.2") {
				return NetworkBinding{Pinned: true, Handle: 0x123456789abcdef0}
			}
			return NetworkBinding{}
		},
		exchange: func(_ context.Context, handle uint64, _ []byte, q dnsmessage.Question) (dnsExchangeResult, error) {
			gotHandle = handle
			// 故意使用与请求不同的上游事务 ID，验证网关强制对齐回请求 ID。
			resp := dnsmessage.Message{
				Header:    dnsmessage.Header{ID: 0xbeef, Response: true, RecursionDesired: true, RecursionAvailable: true},
				Questions: []dnsmessage.Question{q},
			}
			hdr := dnsmessage.ResourceHeader{Name: q.Name, Class: dnsmessage.ClassINET, TTL: 300}
			switch q.Type {
			case dnsmessage.TypeMX:
				resp.Answers = []dnsmessage.Resource{{Header: hdr, Body: &dnsmessage.MXResource{Pref: 10, MX: dnsmessage.MustNewName("mail.example.com.")}}}
			case dnsmessage.TypeSRV:
				resp.Answers = []dnsmessage.Resource{{Header: hdr, Body: &dnsmessage.SRVResource{Priority: 5, Weight: 10, Port: 443, Target: dnsmessage.MustNewName("svc.example.com.")}}}
			case dnsmessage.TypeTXT:
				resp.Answers = []dnsmessage.Resource{{Header: hdr, Body: &dnsmessage.TXTResource{TXT: []string{"v=spf1 -all"}}}}
			case dnsmessage.Type(65): // HTTPS (RFC 9460)
				resp.Answers = []dnsmessage.Resource{{Header: hdr, Body: &dnsmessage.UnknownResource{Type: dnsmessage.Type(65), Data: []byte{0, 1, 0}}}}
			}
			wire, err := resp.Pack()
			return dnsExchangeResult{wire: wire}, err
		},
	}

	src := netip.MustParseAddr("172.17.0.2")
	for _, tc := range []struct {
		name  string
		qtype dnsmessage.Type
		id    uint16
	}{
		{"MX", dnsmessage.TypeMX, 0x1001},
		{"SRV", dnsmessage.TypeSRV, 0x1002},
		{"TXT", dnsmessage.TypeTXT, 0x1003},
		{"HTTPS", dnsmessage.Type(65), 0x1004},
	} {
		t.Run(tc.name, func(t *testing.T) {
			gotHandle = 0
			raw := srv.answer(packDNSQuery(t, tc.id, "example.com.", tc.qtype, 1232), true, src)
			if gotHandle != 0x123456789abcdef0 {
				t.Fatalf("netHandle = %#x, want 0x123456789abcdef0", gotHandle)
			}
			var reply dnsmessage.Message
			if err := reply.Unpack(raw); err != nil {
				t.Fatalf("unpack reply: %v", err)
			}
			if reply.ID != tc.id || reply.RCode != dnsmessage.RCodeSuccess || len(reply.Answers) != 1 {
				t.Fatalf("unexpected reply: %+v", reply)
			}
		})
	}
}

func TestDNSFailClosedAndLocalhostBypass(t *testing.T) {
	called := false
	srv := dnsServer{
		ctx: t.Context(),
		bindingFor: func(netip.Addr) NetworkBinding {
			return NetworkBinding{Pinned: true, Handle: 0}
		},
		exchange: func(context.Context, uint64, []byte, dnsmessage.Question) (dnsExchangeResult, error) {
			called = true
			return dnsExchangeResult{}, errors.New("must not be called")
		},
	}

	// 外部域名在 fail-closed 下必须直接回 SERVFAIL，绝不调用上游。
	extRaw := srv.answer(packDNSQuery(t, 0x2222, "example.com.", dnsmessage.TypeA, 0), true, netip.Addr{})
	if called {
		t.Fatal("fail-closed DNS invoked upstream resolver")
	}
	var extReply dnsmessage.Message
	if err := extReply.Unpack(extRaw); err != nil || extReply.ID != 0x2222 || extReply.RCode != dnsmessage.RCodeServerFailure {
		t.Fatalf("fail-closed reply = %+v err=%v", extReply, err)
	}

	// RFC 6761 localhost. / *.localhost. / 回环 PTR 在断网时仍应本地应答。
	for _, tc := range []struct {
		name  string
		qtype dnsmessage.Type
		want  int
	}{
		{"localhost.", dnsmessage.TypeA, 1},
		{"sub.localhost.", dnsmessage.TypeAAAA, 1},
		{"localhost.", dnsmessage.TypeTXT, 0},
		{"1.0.0.127.in-addr.arpa.", dnsmessage.TypePTR, 1},
	} {
		raw := srv.answer(packDNSQuery(t, 0x3333, tc.name, tc.qtype, 0), true, netip.Addr{})
		var msg dnsmessage.Message
		if err := msg.Unpack(raw); err != nil || msg.RCode != dnsmessage.RCodeSuccess || len(msg.Answers) != tc.want {
			t.Fatalf("local %s %v: reply=%+v err=%v", tc.name, tc.qtype, msg, err)
		}
	}
	if called {
		t.Fatal("localhost query invoked upstream resolver")
	}
}

func TestDNSTruncationAndBoundarySafety(t *testing.T) {
	bigPayload := strings.Repeat("a", 200)
	srv := dnsServer{
		ctx: t.Context(),
		exchange: func(_ context.Context, _ uint64, _ []byte, q dnsmessage.Question) (dnsExchangeResult, error) {
			switch q.Name.String() {
			case "big.example.":
				resp := dnsmessage.Message{
					Header:    dnsmessage.Header{Response: true, RecursionDesired: true, RecursionAvailable: true},
					Questions: []dnsmessage.Question{q},
				}
				hdr := dnsmessage.ResourceHeader{Name: q.Name, Class: dnsmessage.ClassINET, TTL: 60}
				for range 8 {
					resp.Answers = append(resp.Answers, dnsmessage.Resource{Header: hdr, Body: &dnsmessage.TXTResource{TXT: []string{bigPayload}}})
				}
				wire, err := resp.Pack()
				return dnsExchangeResult{wire: wire}, err
			case "over8k.example.":
				return dnsExchangeResult{rcode: dnsmessage.RCodeSuccess, truncated: true}, nil
			case "short.example.":
				return dnsExchangeResult{wire: []byte{1, 2, 3}, rcode: dnsmessage.RCodeNameError}, nil
			case "emsgsize.example.":
				return dnsExchangeResult{}, unix.EMSGSIZE
			case "stale-net.example.":
				return dnsExchangeResult{}, unix.EINVAL
			default:
				return dnsExchangeResult{}, errors.New("unexpected")
			}
		},
	}

	// 大包：UDP 截断设 TC=1，TCP 完整返回。
	bigQ := packDNSQuery(t, 0x4001, "big.example.", dnsmessage.TypeTXT, 1232)
	var udpMsg, tcpMsg dnsmessage.Message
	if err := udpMsg.Unpack(srv.answer(bigQ, true, netip.Addr{})); err != nil || !udpMsg.Truncated || udpMsg.RCode != dnsmessage.RCodeSuccess {
		t.Fatalf("UDP big reply = %+v err=%v", udpMsg, err)
	}
	if err := tcpMsg.Unpack(srv.answer(bigQ, false, netip.Addr{})); err != nil || tcpMsg.Truncated || len(tcpMsg.Answers) != 8 {
		t.Fatalf("TCP big reply = %+v err=%v", tcpMsg, err)
	}

	// 超 8192 B：UDP 返回 TC=1，TCP 返回 SERVFAIL，不越界。
	overQ := packDNSQuery(t, 0x4002, "over8k.example.", dnsmessage.TypeTXT, 1232)
	var overUDP, overTCP dnsmessage.Message
	if err := overUDP.Unpack(srv.answer(overQ, true, netip.Addr{})); err != nil || !overUDP.Truncated {
		t.Fatalf("over8k UDP = %+v err=%v", overUDP, err)
	}
	if err := overTCP.Unpack(srv.answer(overQ, false, netip.Addr{})); err != nil || overTCP.RCode != dnsmessage.RCodeServerFailure {
		t.Fatalf("over8k TCP = %+v err=%v", overTCP, err)
	}

	// 短于 12 字节响应不越界，保留合法 RCode。
	var shortMsg dnsmessage.Message
	if err := shortMsg.Unpack(srv.answer(packDNSQuery(t, 0x4003, "short.example.", dnsmessage.TypeA, 0), true, netip.Addr{})); err != nil || shortMsg.ID != 0x4003 || shortMsg.RCode != dnsmessage.RCodeNameError {
		t.Fatalf("short reply = %+v err=%v", shortMsg, err)
	}

	// -EMSGSIZE -> FORMERR；过期句柄 -EINVAL -> SERVFAIL。
	var msgSizeReply, staleReply dnsmessage.Message
	if err := msgSizeReply.Unpack(srv.answer(packDNSQuery(t, 0x4004, "emsgsize.example.", dnsmessage.TypeA, 0), true, netip.Addr{})); err != nil || msgSizeReply.RCode != dnsmessage.RCodeFormatError {
		t.Fatalf("EMSGSIZE reply = %+v err=%v", msgSizeReply, err)
	}
	if err := staleReply.Unpack(srv.answer(packDNSQuery(t, 0x4005, "stale-net.example.", dnsmessage.TypeA, 0), true, netip.Addr{})); err != nil || staleReply.RCode != dnsmessage.RCodeServerFailure {
		t.Fatalf("EINVAL reply = %+v err=%v", staleReply, err)
	}
}

func TestGatewayServeDNSConnFailClosedAndLocal(t *testing.T) {
	g, err := NewBridgeGateway()
	if err != nil {
		t.Fatal(err)
	}
	defer g.Close()

	roundTrip := func(query []byte, udp bool, binding NetworkBinding) dnsmessage.Message {
		t.Helper()
		client, server := net.Pipe()
		defer func() { _ = client.Close() }()
		g.ServeDNSConn(server, udp, binding)
		_ = client.SetDeadline(time.Now().Add(testTimeout))
		framed := binary.BigEndian.AppendUint16(nil, uint16(len(query)))
		if _, err := client.Write(append(framed, query...)); err != nil {
			t.Fatalf("write framed query: %v", err)
		}
		var lenBuf [2]byte
		if _, err := io.ReadFull(client, lenBuf[:]); err != nil {
			t.Fatalf("read reply len: %v", err)
		}
		buf := make([]byte, binary.BigEndian.Uint16(lenBuf[:]))
		if _, err := io.ReadFull(client, buf); err != nil {
			t.Fatalf("read reply body: %v", err)
		}
		var msg dnsmessage.Message
		if err := msg.Unpack(buf); err != nil {
			t.Fatalf("unpack reply: %v", err)
		}
		return msg
	}

	failClosed := NetworkBinding{Pinned: true, Handle: 0}
	if msg := roundTrip(packDNSQuery(t, 0x5001, "example.com.", dnsmessage.TypeA, 0), true, failClosed); msg.ID != 0x5001 || msg.RCode != dnsmessage.RCodeServerFailure {
		t.Fatalf("ServeDNSConn fail-closed = %+v", msg)
	}
	if msg := roundTrip(packDNSQuery(t, 0x5002, "localhost.", dnsmessage.TypeA, 0), true, failClosed); msg.ID != 0x5002 || msg.RCode != dnsmessage.RCodeSuccess || len(msg.Answers) != 1 {
		t.Fatalf("ServeDNSConn localhost = %+v", msg)
	}
}

func TestHostSocketBinderFailClosedAndExemptions(t *testing.T) {
	var calls []uint64
	binder := NewHostSocketBinder()
	binder.bindFD = func(handle uint64, _ int) error {
		calls = append(calls, handle)
		return nil
	}

	var boundNet atomicbitops.Uint64
	extV4 := makeSockaddrV4([4]byte{1, 1, 1, 1}, 443)
	extV6Short := makeSockaddrV6(netip.MustParseAddr("2001:4860:4860::8888").As16(), 443)[:24]
	loV4 := makeSockaddrV4([4]byte{127, 0, 0, 1}, 53)
	unspecV4 := makeSockaddrV4([4]byte{0, 0, 0, 0}, 0)
	loV4InV6 := makeSockaddrV6(netip.AddrFrom4([4]byte{127, 0, 0, 1}).As16(), 53)
	loV6Short := makeSockaddrV6(netip.MustParseAddr("::1").As16(), 53)[:24]
	afUnspecDisconnect := make([]byte, 16)
	binary.NativeEndian.PutUint16(afUnspecDisconnect[0:2], unix.AF_UNSPEC)
	afUnspecExtV4 := makeSockaddrV4([4]byte{8, 8, 8, 8}, 53)
	binary.NativeEndian.PutUint16(afUnspecExtV4[0:2], unix.AF_UNSPEC)

	// Fail-closed: 外网（含 24 字节 SIN6_LEN_RFC2133、AF_INET6 双栈 16 字节 sockaddr_in
	// 与 AF_INET SendMsg AF_UNSPEC）均必须返回 ENETUNREACH；回环与 connect(AF_UNSPEC) 放行。
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 0})
	for _, blocked := range []struct {
		name      string
		family    int
		sa        []byte
		isConnect bool
	}{
		{"v4-connect", unix.AF_INET, extV4, true},
		{"v6-24byte-connect", unix.AF_INET6, extV6Short, true},
		{"v6-24byte-sendmsg", unix.AF_INET6, extV6Short, false},
		{"v6-dualstack-v4-sendmsg", unix.AF_INET6, extV4, false},
		{"v6-dualstack-v4-connect", unix.AF_INET6, extV4, true},
		{"v4-af-unspec-sendmsg", unix.AF_INET, afUnspecExtV4, false},
	} {
		if err := binder.BindOutbound(blocked.family, 9, blocked.sa, blocked.isConnect, &boundNet); !errors.Is(err, unix.ENETUNREACH) {
			t.Fatalf("fail-closed %s = %v, want ENETUNREACH", blocked.name, err)
		}
	}
	for _, exempt := range []struct {
		family    int
		sa        []byte
		isConnect bool
	}{
		{unix.AF_INET, loV4, true},
		{unix.AF_INET6, loV4, false},
		{unix.AF_INET, unspecV4, true},
		{unix.AF_INET6, loV4InV6, false},
		{unix.AF_INET6, loV6Short, true},
		{unix.AF_INET, afUnspecDisconnect, true},
	} {
		if err := binder.BindOutbound(exempt.family, 9, exempt.sa, exempt.isConnect, &boundNet); err != nil {
			t.Fatalf("exempt sockaddr failed under fail-closed: %v", err)
		}
	}
	if len(calls) != 0 {
		t.Fatalf("unexpected bind calls under fail-closed: %v", calls)
	}
}

func TestHostSocketBinderCachingHotSwitchAndShortV6LocalDNS(t *testing.T) {
	var calls []uint64
	binder := NewHostSocketBinder()
	binder.bindFD = func(handle uint64, _ int) error {
		calls = append(calls, handle)
		return nil
	}

	var boundNet atomicbitops.Uint64
	extV4 := makeSockaddrV4([4]byte{1, 1, 1, 1}, 443)
	extV6Short := makeSockaddrV6(netip.MustParseAddr("2001:4860:4860::8888").As16(), 443)[:24]

	// 绑定 H1：连续两次发送只触发一次 bindFD（零热路径重复 IPC）。
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 101})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, true, &boundNet); err != nil {
		t.Fatalf("bind H1 first: %v", err)
	}
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); err != nil {
		t.Fatalf("bind H1 cached: %v", err)
	}
	if len(calls) != 1 || calls[0] != 101 {
		t.Fatalf("calls after H1 = %v, want [101]", calls)
	}

	// 热切换到 H2：触发一次新绑定。
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 202})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); err != nil {
		t.Fatalf("bind H2: %v", err)
	}
	if len(calls) != 2 || calls[1] != 202 {
		t.Fatalf("calls after H2 = %v, want [101 202]", calls)
	}

	// 断网 fail-closed 清空缓存；恢复相同句柄 H2 时必须重新绑定。
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 0})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); !errors.Is(err, unix.ENETUNREACH) {
		t.Fatalf("fail-closed after H2 = %v", err)
	}
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 202})
	if err := binder.BindOutbound(unix.AF_INET6, 9, extV6Short, false, &boundNet); err != nil {
		t.Fatalf("rebind H2: %v", err)
	}
	if len(calls) != 3 || calls[2] != 202 {
		t.Fatalf("calls after rebind = %v, want [101 202 202]", calls)
	}

	// 24 字节 sockaddr_in6 也能安全通过 LocalDNS 改写与还原而不越界 panic。
	l, err := ServeLocalDNS()
	if err != nil {
		t.Fatalf("ServeLocalDNS: %v", err)
	}
	defer l.Close()
	shortV4InV6 := makeSockaddrV6(netip.AddrFrom4(sentinelV4Gateway).As16(), 53)[:24]
	rw, ok := l.RewriteOutbound(unix.AF_INET6, unix.SOCK_DGRAM, shortV4InV6)
	if !ok || len(rw) != 24 {
		t.Fatalf("24-byte v4-in-v6 rewrite = (%d bytes, %v)", len(rw), ok)
	}
	if back, ok := l.RestoreInbound(unix.AF_INET6, unix.SOCK_DGRAM, rw); !ok || len(back) != 24 {
		t.Fatalf("24-byte v4-in-v6 restore = (%d bytes, %v)", len(back), ok)
	}
}

func TestHostSocketBinderPreservesBoundNetOnBindAndUnbindFailure(t *testing.T) {
	binder := NewHostSocketBinder()
	failErr := errors.New("fwmarkd unavailable")
	var calls []uint64
	shouldFail := false
	binder.bindFD = func(handle uint64, _ int) error {
		calls = append(calls, handle)
		if shouldFail {
			return failErr
		}
		return nil
	}

	var boundNet atomicbitops.Uint64
	extV4 := makeSockaddrV4([4]byte{1, 1, 1, 1}, 443)

	// Bind network 101.
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 101})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); err != nil {
		t.Fatalf("initial bind 101: %v", err)
	}

	// Failed hot switch to 202 must preserve cached boundNet (101).
	shouldFail = true
	binder.SetBinding(NetworkBinding{Pinned: true, Handle: 202})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); !errors.Is(err, failErr) {
		t.Fatalf("hot switch failure = %v, want %v", err, failErr)
	}
	if got := boundNet.Load(); got != 101 {
		t.Fatalf("boundNet after failed switch = %d, want 101", got)
	}

	// Switching to unpinned must attempt unbind(0); on failure, boundNet remains 101.
	binder.SetBinding(NetworkBinding{Pinned: false})
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); !errors.Is(err, failErr) {
		t.Fatalf("unbind failure = %v, want %v", err, failErr)
	}
	if got := boundNet.Load(); got != 101 {
		t.Fatalf("boundNet after failed unbind = %d, want 101", got)
	}

	// Once fwmarkd recovers, unbind succeeds and clears boundNet.
	shouldFail = false
	if err := binder.BindOutbound(unix.AF_INET, 9, extV4, false, &boundNet); err != nil {
		t.Fatalf("unbind retry: %v", err)
	}
	if got := boundNet.Load(); got != 0 {
		t.Fatalf("boundNet after successful unbind = %d, want 0", got)
	}
	wantCalls := []uint64{101, 202, 0, 0}
	if len(calls) != len(wantCalls) {
		t.Fatalf("calls = %v, want %v", calls, wantCalls)
	}
	for i := range wantCalls {
		if calls[i] != wantCalls[i] {
			t.Fatalf("calls = %v, want %v", calls, wantCalls)
		}
	}
}
