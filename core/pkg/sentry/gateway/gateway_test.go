//go:build linux || android

package gateway

import (
	"bytes"
	"context"
	"encoding/binary"
	"io"
	"net"
	"net/netip"
	"strings"
	"testing"
	"time"

	"golang.org/x/net/dns/dnsmessage"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/icmp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
	"gvisor.dev/gvisor/pkg/waiter"
)

const testTimeout = 10 * time.Second

func newTestGateway(t *testing.T, ports ...Port) (*Gateway, *stack.Stack) {
	t.Helper()
	guest := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4},
	})
	g, err := Attach(guest, ports)
	if err != nil {
		guest.Destroy()
		t.Fatal(err)
	}
	t.Cleanup(func() {
		g.Close()
		guest.Destroy()
	})
	return g, guest
}

// hostNetwork 返回本机一个非回环 IPv4 地址及其子网：guest 发往回环地址
// 的包不出 eth0，测试服务须监听在外部地址上。
func hostNetwork(t *testing.T) (netip.Addr, netip.Prefix) {
	t.Helper()
	interfaces, err := net.Interfaces()
	if err != nil {
		t.Fatal(err)
	}
	for _, link := range interfaces {
		if link.Flags&net.FlagUp == 0 || link.Flags&net.FlagLoopback != 0 {
			continue
		}
		addresses, err := link.Addrs()
		if err != nil {
			continue
		}
		for _, address := range addresses {
			network, ok := address.(*net.IPNet)
			if !ok || network.IP.To4() == nil {
				continue
			}
			ip, _ := netip.AddrFromSlice(network.IP.To4())
			ones, _ := network.Mask.Size()
			if classify(tcpip.AddrFrom4(ip.As4())) == external {
				return ip, netip.PrefixFrom(ip, ones)
			}
		}
	}
	t.Skip("没有可经网关访问的非回环 IPv4 地址")
	return netip.Addr{}, netip.Prefix{}
}

func fullAddress(address netip.AddrPort) tcpip.FullAddress {
	return tcpip.FullAddress{Addr: tcpip.AddrFrom4(address.Addr().As4()), Port: address.Port()}
}

func testContext(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(t.Context(), testTimeout)
	t.Cleanup(cancel)
	return ctx
}

func TestTCPHalfCloseThroughGateway(t *testing.T) {
	host, _ := hostNetwork(t)
	_, guest := newTestGateway(t)
	listener, err := net.ListenTCP("tcp4", net.TCPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		defer func() { _ = conn.Close() }()
		request, _ := io.ReadAll(conn)
		_, _ = conn.Write(append([]byte("echo:"), request...))
	}()
	conn, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(listener.Addr().(*net.TCPAddr).AddrPort()), ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	if _, err := conn.Write([]byte("hello")); err != nil {
		t.Fatal(err)
	}
	if err := conn.CloseWrite(); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
	if reply, err := io.ReadAll(conn); err != nil || string(reply) != "echo:hello" {
		t.Fatalf("reply=%q error=%v", reply, err)
	}
}

func TestTCPConnectErrors(t *testing.T) {
	host, network := hostNetwork(t)
	_, guest := newTestGateway(t)
	closed, err := net.ListenTCP("tcp4", net.TCPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
	if err != nil {
		t.Fatal(err)
	}
	refused := closed.Addr().(*net.TCPAddr).AddrPort()
	_ = closed.Close()
	if _, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(refused), ipv4.ProtocolNumber); err == nil || !strings.Contains(err.Error(), "refused") {
		t.Fatalf("closed port: %v", err)
	}
	// Linux 拒绝 TCP 连接子网广播地址（ENETUNREACH）；网关以 ICMP 网络
	// 不可达转告，guest 按引用的 SYN 匹配连接并立即失败。
	if network.Bits() > 30 {
		t.Skipf("%v 没有子网广播地址", network)
	}
	base := network.Masked().Addr().As4()
	var broadcast [4]byte
	binary.BigEndian.PutUint32(broadcast[:], binary.BigEndian.Uint32(base[:])|^uint32(0)>>network.Bits())
	target := netip.AddrPortFrom(netip.AddrFrom4(broadcast), 80)
	if _, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(target), ipv4.ProtocolNumber); err == nil || !strings.Contains(err.Error(), "unreachable") {
		t.Fatalf("broadcast %v: %v", target, err)
	}
}

func TestUDPMappingAndFiltering(t *testing.T) {
	host, _ := hostNetwork(t)
	g, guest := newTestGateway(t)
	listen := func() *net.UDPConn {
		conn, err := net.ListenUDP("udp4", net.UDPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = conn.Close() })
		_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
		return conn
	}
	first, second, stranger := listen(), listen(), listen()
	client, err := gonet.DialUDP(guest, nil, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = client.Close() }()
	buf := make([]byte, 64)
	sources := make([]netip.AddrPort, 0, 2)
	for _, server := range []*net.UDPConn{first, second} {
		if _, err := client.WriteTo([]byte("ping"), server.LocalAddr()); err != nil {
			t.Fatal(err)
		}
		size, from, err := server.ReadFromUDPAddrPort(buf)
		if err != nil || string(buf[:size]) != "ping" {
			t.Fatalf("server read %q: %v", buf[:size], err)
		}
		sources = append(sources, from)
	}
	if sources[0] != sources[1] {
		t.Fatalf("映射随目的地址变化: %v", sources)
	}
	if _, err := stranger.WriteToUDPAddrPort([]byte("intruder"), sources[0]); err != nil {
		t.Fatal(err)
	}
	if _, err := first.WriteToUDPAddrPort([]byte("reply"), sources[0]); err != nil {
		t.Fatal(err)
	}
	_ = client.SetReadDeadline(time.Now().Add(time.Second))
	var received []string
	for {
		size, from, err := client.ReadFrom(buf)
		if err != nil {
			break
		}
		received = append(received, from.String()+" "+string(buf[:size]))
	}
	if want := first.LocalAddr().String() + " reply"; len(received) != 1 || received[0] != want {
		t.Fatalf("guest 收到 %q，期望 %q", received, want)
	}
	if g.sockets.Load() != 1 {
		t.Fatalf("Android socket 数 %d", g.sockets.Load())
	}
}

func TestEchoThroughGateway(t *testing.T) {
	host, _ := hostNetwork(t)
	_, guest := newTestGateway(t)
	var queue waiter.Queue
	endpoint, tcpErr := guest.NewEndpoint(icmp.ProtocolNumber4, ipv4.ProtocolNumber, &queue)
	if tcpErr != nil {
		t.Fatal(tcpErr)
	}
	defer endpoint.Close()
	entry, readable := waiter.NewChannelEntry(waiter.ReadableEvents)
	queue.EventRegister(&entry)
	defer queue.EventUnregister(&entry)
	request := header.ICMPv4(make([]byte, header.ICMPv4MinimumSize+4))
	request.SetType(header.ICMPv4Echo)
	request.SetSequence(7)
	copy(request.Payload(), "ping")
	to := tcpip.FullAddress{Addr: tcpip.AddrFrom4(host.As4())}
	if _, err := endpoint.Write(bytes.NewReader(request), tcpip.WriteOptions{To: &to}); err != nil {
		t.Fatal(err)
	}
	var reply bytes.Buffer
	for {
		result, err := endpoint.Read(&reply, tcpip.ReadOptions{NeedRemoteAddr: true})
		if _, wouldBlock := err.(*tcpip.ErrWouldBlock); wouldBlock {
			select {
			case <-readable:
				continue
			case <-time.After(testTimeout):
				t.Fatal("没有收到 echo 应答")
			}
		}
		if err != nil {
			t.Fatal(err)
		}
		message := header.ICMPv4(reply.Bytes())
		if result.RemoteAddr.Addr != to.Addr || message.Type() != header.ICMPv4EchoReply ||
			message.Sequence() != 7 || string(message.Payload()) != "ping" {
			t.Fatalf("应答 %v from %v", message, result.RemoteAddr.Addr)
		}
		return
	}
}

func TestDNSAnswersAddressQueries(t *testing.T) {
	_, guest := newTestGateway(t)
	conn, err := gonet.DialUDP(guest, nil, &tcpip.FullAddress{Addr: dnsAddress, Port: 53}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	query := func(kind dnsmessage.Type) dnsmessage.Message {
		message := dnsmessage.Message{
			Header:    dnsmessage.Header{ID: uint16(kind), RecursionDesired: true},
			Questions: []dnsmessage.Question{{Name: dnsmessage.MustNewName("localhost."), Type: kind, Class: dnsmessage.ClassINET}},
		}
		packed, err := message.Pack()
		if err != nil {
			t.Fatal(err)
		}
		if _, err := conn.Write(packed); err != nil {
			t.Fatal(err)
		}
		_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
		buf := make([]byte, 512)
		size, err := conn.Read(buf)
		if err != nil {
			t.Fatal(err)
		}
		var reply dnsmessage.Message
		if err := reply.Unpack(buf[:size]); err != nil || reply.Header.ID != message.Header.ID {
			t.Fatalf("应答 %v: %v", reply, err)
		}
		return reply
	}
	reply := query(dnsmessage.TypeA)
	found := false
	for _, answer := range reply.Answers {
		if a, ok := answer.Body.(*dnsmessage.AResource); ok && a.A == [4]byte{127, 0, 0, 1} {
			found = true
		}
	}
	if reply.Header.RCode != dnsmessage.RCodeSuccess || !found {
		t.Fatalf("localhost A: %v", reply)
	}
	if reply := query(dnsmessage.TypeTXT); reply.Header.RCode != dnsmessage.RCodeNotImplemented {
		t.Fatalf("TXT: %v", reply)
	}
}

// 网关栈不进入 checkpoint：它关闭的端点不能留在随内核保存的 dangling 集合里。
func TestClosedEndpointsAreNotSaved(t *testing.T) {
	_, guest := newTestGateway(t)
	conn, err := gonet.DialContextTCP(testContext(t), guest, tcpip.FullAddress{Addr: dnsAddress, Port: 53}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	// 无法解析的查询让网关先关闭连接，它的端点停在 FIN_WAIT_2。
	if _, err := conn.Write([]byte{0, 1, 0}); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
	if _, err := io.ReadAll(conn); err != nil {
		t.Fatal(err)
	}
	for _, endpoint := range tcpip.GetDanglingEndpoints() {
		if info := endpoint.Info().(*stack.TransportEndpointInfo); info.ID.LocalAddress == dnsAddress {
			t.Fatalf("网关端点 %+v 进入了 dangling 集合", info.ID)
		}
	}
}

func TestPublishedPorts(t *testing.T) {
	loopback := netip.MustParseAddrPort("127.0.0.1:0")
	g, guest := newTestGateway(t, Port{Protocol: "tcp", Host: loopback, Guest: 80}, Port{Protocol: "udp", Host: loopback, Guest: 53})
	listener, err := gonet.ListenTCP(guest, tcpip.FullAddress{Port: 80}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		defer func() { _ = conn.Close() }()
		request, _ := io.ReadAll(conn)
		_, _ = conn.Write([]byte(conn.RemoteAddr().(*net.TCPAddr).IP.String() + " " + string(request)))
	}()
	server, err := gonet.DialUDP(guest, &tcpip.FullAddress{Port: 53}, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = server.Close() }()
	go func() {
		buf := make([]byte, 64)
		size, from, err := server.ReadFrom(buf)
		if err == nil {
			_, _ = server.WriteTo(append([]byte(from.(*net.UDPAddr).IP.String()+" "), buf[:size]...), from)
		}
	}()

	tcpConn, err := net.DialTimeout("tcp", g.listeners[0].(net.Listener).Addr().String(), testTimeout)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tcpConn.Close() }()
	_ = tcpConn.SetDeadline(time.Now().Add(testTimeout))
	if _, err := tcpConn.Write([]byte("GET")); err != nil {
		t.Fatal(err)
	}
	if err := tcpConn.(*net.TCPConn).CloseWrite(); err != nil {
		t.Fatal(err)
	}
	if reply, err := io.ReadAll(tcpConn); err != nil || string(reply) != "10.0.2.2 GET" {
		t.Fatalf("TCP reply=%q error=%v", reply, err)
	}

	udpConn, err := net.Dial("udp", g.listeners[1].(net.PacketConn).LocalAddr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = udpConn.Close() }()
	_ = udpConn.SetDeadline(time.Now().Add(testTimeout))
	if _, err := udpConn.Write([]byte("query")); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, 64)
	if size, err := udpConn.Read(buf); err != nil || string(buf[:size]) != "10.0.2.2 query" {
		t.Fatalf("UDP reply=%q error=%v", buf[:size], err)
	}
}

func TestCloseReleasesEth0AndSockets(t *testing.T) {
	host, _ := hostNetwork(t)
	guest := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4},
	})
	defer guest.Destroy()
	g, err := Attach(guest, nil)
	if err != nil {
		t.Fatal(err)
	}
	server, err := net.ListenUDP("udp4", net.UDPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = server.Close() }()
	client, err := gonet.DialUDP(guest, nil, &tcpip.FullAddress{Addr: tcpip.AddrFrom4(host.As4()), Port: uint16(server.LocalAddr().(*net.UDPAddr).Port)}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = client.Close() }()
	if _, err := client.Write([]byte("x")); err != nil {
		t.Fatal(err)
	}
	_ = server.SetReadDeadline(time.Now().Add(testTimeout))
	if _, _, err := server.ReadFrom(make([]byte, 8)); err != nil {
		t.Fatal(err)
	}
	g.Close()
	if sockets := g.sockets.Load(); sockets != 0 || len(guest.NICInfo()) != 0 {
		t.Fatalf("关闭后 socket=%d 网卡=%v", sockets, guest.NICInfo())
	}
}
