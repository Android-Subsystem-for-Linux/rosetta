//go:build linux || android

package gateway

import (
	"io"
	"net"
	"net/netip"
	"testing"
	"time"

	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/link/loopback"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// newLoopbackStack 返回 lo 带 127.0.0.1/8 的 guest 栈。
func newLoopbackStack(t *testing.T) *stack.Stack {
	t.Helper()
	s := newGuestStack()
	t.Cleanup(s.Destroy)
	if err := s.CreateNIC(1, loopback.New()); err != nil {
		t.Fatal(err)
	}
	address := tcpip.ProtocolAddress{
		Protocol:          ipv4.ProtocolNumber,
		AddressWithPrefix: tcpip.AddressWithPrefix{Address: tcpip.AddrFrom4([4]byte{127, 0, 0, 1}), PrefixLen: 8},
	}
	if err := s.AddProtocolAddress(1, address, stack.AddressProperties{}); err != nil {
		t.Fatal(err)
	}
	s.SetRouteTable([]tcpip.Route{{Destination: address.AddressWithPrefix.Subnet(), NIC: 1}})
	return s
}

var resolverAddress = tcpip.FullAddress{Addr: tcpip.AddrFrom4([4]byte{127, 0, 0, 11}), Port: 53}

func TestRedirectReachesTheHostService(t *testing.T) {
	s := newLoopbackStack(t)

	// Android 上的服务以 UDP 与 TCP 回显。
	packets, err := net.ListenUDP("udp", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = packets.Close() })
	go func() {
		buf := make([]byte, 64)
		for {
			n, from, err := packets.ReadFromUDP(buf)
			if err != nil {
				return
			}
			_, _ = packets.WriteToUDP(buf[:n], from)
		}
	}()
	streams, err := net.ListenTCP("tcp", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = streams.Close() })
	go func() {
		conn, err := streams.Accept()
		if err != nil {
			return
		}
		_, _ = io.Copy(conn, conn)
		_ = conn.Close()
	}()

	for _, redirect := range []struct {
		network string
		host    net.Addr
	}{{"udp", packets.LocalAddr()}, {"tcp", streams.Addr()}} {
		host := netip.MustParseAddrPort(redirect.host.String())
		r, err := NewRedirect(s, redirect.network, resolverAddress, ipv4.ProtocolNumber, host)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(r.Close)
	}

	udpClient, err := gonet.DialUDP(s, nil, &resolverAddress, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = udpClient.Close() }()
	if got := exchangeOnce(t, udpClient); got != "query" {
		t.Fatalf("UDP reply %q", got)
	}

	tcpClient, err := gonet.DialTCP(s, resolverAddress, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tcpClient.Close() }()
	if got := exchangeOnce(t, tcpClient); got != "query" {
		t.Fatalf("TCP reply %q", got)
	}
}

func exchangeOnce(t *testing.T, conn net.Conn) string {
	t.Helper()
	_ = conn.SetDeadline(time.Now().Add(testTimeout))
	if _, err := conn.Write([]byte("query")); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, 64)
	n, err := conn.Read(buf)
	if err != nil {
		t.Fatal(err)
	}
	return string(buf[:n])
}
