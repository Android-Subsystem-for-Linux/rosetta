//go:build linux || android

package gateway

import (
	"bytes"
	"encoding/binary"
	"io"
	"net"
	"net/netip"
	"testing"
	"time"

	"golang.org/x/net/dns/dnsmessage"
	"golang.org/x/sys/unix"
)

func makeSockaddrV4(ip [4]byte, port uint16) []byte {
	b := make([]byte, 16)
	binary.NativeEndian.PutUint16(b[0:2], unix.AF_INET)
	binary.BigEndian.PutUint16(b[2:4], port)
	copy(b[4:8], ip[:])
	return b
}

func makeSockaddrV6(ip [16]byte, port uint16) []byte {
	b := make([]byte, 28)
	binary.NativeEndian.PutUint16(b[0:2], unix.AF_INET6)
	binary.BigEndian.PutUint16(b[2:4], port)
	copy(b[8:24], ip[:])
	return b
}

func TestLocalDNSRewriteAndRestore(t *testing.T) {
	l, err := ServeLocalDNS()
	if err != nil {
		t.Fatalf("ServeLocalDNS: %v", err)
	}
	defer l.Close()

	// Distinct IPv4 sentinels map to distinct ports and restore unambiguously.
	for _, stype := range []int{unix.SOCK_DGRAM, unix.SOCK_STREAM} {
		origA := makeSockaddrV4(sentinelV4Gateway, 53)
		origB := makeSockaddrV4(sentinelV4Local, 53)
		rwA, okA := l.RewriteOutbound(unix.AF_INET, stype, origA)
		rwB, okB := l.RewriteOutbound(unix.AF_INET, stype, origB)
		if !okA || !okB {
			t.Fatalf("stype %d: rewrite failed (%v, %v)", stype, okA, okB)
		}
		if bytes.Equal(rwA, rwB) {
			t.Fatalf("stype %d: distinct sentinels collided on %x", stype, rwA)
		}
		if [4]byte(rwA[4:8]) != loopbackV4 || [4]byte(rwB[4:8]) != loopbackV4 {
			t.Fatalf("stype %d: expected loopback target", stype)
		}
		backA, ok := l.RestoreInbound(unix.AF_INET, stype, rwA)
		if !ok || !bytes.Equal(backA, origA) {
			t.Fatalf("stype %d: restore A = (%x, %v), want %x", stype, backA, ok, origA)
		}
		backB, ok := l.RestoreInbound(unix.AF_INET, stype, rwB)
		if !ok || !bytes.Equal(backB, origB) {
			t.Fatalf("stype %d: restore B = (%x, %v), want %x", stype, backB, ok, origB)
		}

		// Dual-stack IPv4-mapped IPv6 preserves 28-byte sockaddr_in6.
		mappedOrig := makeSockaddrV6(netip.AddrFrom4(sentinelV4Gateway).As16(), 53)
		mappedRW, ok := l.RewriteOutbound(unix.AF_INET6, stype, mappedOrig)
		if !ok || len(mappedRW) != 28 {
			t.Fatalf("stype %d: v4-in-v6 rewrite = (%d bytes, %v)", stype, len(mappedRW), ok)
		}
		if got := netip.AddrFrom16([16]byte(mappedRW[8:24])); !got.Is4In6() || got.Unmap().As4() != loopbackV4 {
			t.Fatalf("stype %d: v4-in-v6 rewritten addr = %v", stype, got)
		}
		mappedBack, ok := l.RestoreInbound(unix.AF_INET6, stype, mappedRW)
		if !ok || !bytes.Equal(mappedBack, mappedOrig) {
			t.Fatalf("stype %d: v4-in-v6 restore = (%x, %v), want %x", stype, mappedBack, ok, mappedOrig)
		}
	}

	// Non-53 or non-sentinel targets pass through untouched.
	if _, ok := l.RewriteOutbound(unix.AF_INET, unix.SOCK_DGRAM, makeSockaddrV4([4]byte{8, 8, 8, 8}, 53)); ok {
		t.Fatal("8.8.8.8:53 must not be rewritten")
	}
	if _, ok := l.RewriteOutbound(unix.AF_INET, unix.SOCK_DGRAM, makeSockaddrV4(sentinelV4Gateway, 5353)); ok {
		t.Fatal("non-53 port must not be rewritten")
	}
}

func TestLocalDNSAnswersUDPAndTCP(t *testing.T) {
	l, err := ServeLocalDNS()
	if err != nil {
		t.Fatalf("ServeLocalDNS: %v", err)
	}
	defer l.Close()

	queryMsg := dnsmessage.Message{
		Header: dnsmessage.Header{ID: 0x4242, RecursionDesired: true},
		Questions: []dnsmessage.Question{{
			Name:  dnsmessage.MustNewName("localhost."),
			Type:  dnsmessage.TypeA,
			Class: dnsmessage.ClassINET,
		}},
	}
	raw, err := queryMsg.Pack()
	if err != nil {
		t.Fatalf("pack query: %v", err)
	}

	rwUDP, ok := l.RewriteOutbound(unix.AF_INET, unix.SOCK_DGRAM, makeSockaddrV4(sentinelV4Gateway, 53))
	if !ok {
		t.Fatal("missing udp rewrite for 10.0.2.3:53")
	}
	udpTarget := netip.AddrPortFrom(netip.AddrFrom4([4]byte(rwUDP[4:8])), binary.BigEndian.Uint16(rwUDP[2:4]))
	uconn, err := net.DialUDP("udp4", nil, net.UDPAddrFromAddrPort(udpTarget))
	if err != nil {
		t.Fatalf("dial local dns udp: %v", err)
	}
	defer func() { _ = uconn.Close() }()
	_ = uconn.SetDeadline(time.Now().Add(5 * time.Second))
	if _, err := uconn.Write(raw); err != nil {
		t.Fatalf("write udp query: %v", err)
	}
	buf := make([]byte, 1500)
	n, err := uconn.Read(buf)
	if err != nil {
		t.Fatalf("read udp reply: %v", err)
	}
	var parser dnsmessage.Parser
	hdr, err := parser.Start(buf[:n])
	if err != nil || !hdr.Response || hdr.ID != 0x4242 {
		t.Fatalf("unexpected udp reply hdr=%+v err=%v", hdr, err)
	}

	rwTCP, ok := l.RewriteOutbound(unix.AF_INET, unix.SOCK_STREAM, makeSockaddrV4(sentinelV4Gateway, 53))
	if !ok {
		t.Fatal("missing tcp rewrite for 10.0.2.3:53")
	}
	tcpTarget := netip.AddrPortFrom(netip.AddrFrom4([4]byte(rwTCP[4:8])), binary.BigEndian.Uint16(rwTCP[2:4]))
	tconn, err := net.DialTCP("tcp4", nil, net.TCPAddrFromAddrPort(tcpTarget))
	if err != nil {
		t.Fatalf("dial local dns tcp: %v", err)
	}
	defer func() { _ = tconn.Close() }()
	_ = tconn.SetDeadline(time.Now().Add(5 * time.Second))
	framed := binary.BigEndian.AppendUint16(nil, uint16(len(raw)))
	if _, err := tconn.Write(append(framed, raw...)); err != nil {
		t.Fatalf("write tcp query: %v", err)
	}
	var lenBuf [2]byte
	if _, err := io.ReadFull(tconn, lenBuf[:]); err != nil {
		t.Fatalf("read tcp len: %v", err)
	}
	replyBuf := make([]byte, binary.BigEndian.Uint16(lenBuf[:]))
	if _, err := io.ReadFull(tconn, replyBuf); err != nil {
		t.Fatalf("read tcp reply: %v", err)
	}
	hdr, err = parser.Start(replyBuf)
	if err != nil || !hdr.Response || hdr.ID != 0x4242 {
		t.Fatalf("unexpected tcp reply hdr=%+v err=%v", hdr, err)
	}
}
