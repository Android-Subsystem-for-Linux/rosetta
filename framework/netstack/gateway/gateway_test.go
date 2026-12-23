//go:build linux || android

package gateway

import (
	"bytes"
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
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/icmp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
	"gvisor.dev/gvisor/pkg/waiter"
)

const testTimeout = 10 * time.Second

// testFamilies 给按地址族运行的子测试命名。
var testFamilies = []struct {
	name string
	*family
}{{"IPv4", &ipv4Family}, {"IPv6", &ipv6Family}}

func newGuestStack() *stack.Stack {
	return stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocol, udp.NewProtocol, icmp.NewProtocol4, icmp.NewProtocol6},
	})
}

func newTestGateway(t *testing.T, ports ...Port) (*Gateway, *stack.Stack) {
	t.Helper()
	guest := newGuestStack()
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

// hostNetwork 返回本机 f 地址族的一个经网关可达的地址及其子网：guest 发往
// 回环地址的包不出 eth0，测试服务须监听在外部地址上。
func hostNetwork(t *testing.T, f *family) (netip.Addr, netip.Prefix) {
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
			if !ok {
				continue
			}
			ip, _ := netip.AddrFromSlice(network.IP)
			ip = ip.Unmap()
			ones, _ := network.Mask.Size()
			if familyOf(ip) == f && classify(ip) == DestExternal {
				return ip, netip.PrefixFrom(ip, ones)
			}
		}
	}
	t.Skip("本机没有这个地址族的、可经网关访问的地址")
	return netip.Addr{}, netip.Prefix{}
}

func fullAddress(address netip.AddrPort) tcpip.FullAddress {
	return tcpip.FullAddress{Addr: address.Addr(), Port: address.Port()}
}

func testContext(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(t.Context(), testTimeout)
	t.Cleanup(cancel)
	return ctx
}

func TestTCPHalfCloseThroughGateway(t *testing.T) {
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			host, _ := hostNetwork(t, f.family)
			_, guest := newTestGateway(t)
			listener, err := net.ListenTCP("tcp", net.TCPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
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
			conn, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(listener.Addr().(*net.TCPAddr).AddrPort()), f.protocol)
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
		})
	}
}

func TestTCPConnectRefused(t *testing.T) {
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			host, _ := hostNetwork(t, f.family)
			_, guest := newTestGateway(t)
			closed, err := net.ListenTCP("tcp", net.TCPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
			if err != nil {
				t.Fatal(err)
			}
			refused := closed.Addr().(*net.TCPAddr).AddrPort()
			_ = closed.Close()
			if _, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(refused), f.protocol); err == nil || !strings.Contains(err.Error(), "refused") {
				t.Fatalf("closed port %v: %v", refused, err)
			}
		})
	}
}

// Android 连接失败时，网关以 ICMP 不可达转告，guest 按引用的 SYN 匹配连接并
// 立即失败。
func TestTCPConnectUnreachable(t *testing.T) {
	t.Run("IPv4", func(t *testing.T) {
		// Linux 拒绝 TCP 连接子网广播地址（ENETUNREACH）。
		_, network := hostNetwork(t, &ipv4Family)
		if network.Bits() > 30 {
			t.Skipf("%v 没有子网广播地址", network)
		}
		_, guest := newTestGateway(t)
		base := network.Masked().Addr().As4()
		var broadcast [4]byte
		binary.BigEndian.PutUint32(broadcast[:], binary.BigEndian.Uint32(base[:])|^uint32(0)>>network.Bits())
		target := netip.AddrPortFrom(netip.AddrFrom4(broadcast), 80)
		if _, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(target), ipv4.ProtocolNumber); err == nil || !strings.Contains(err.Error(), "unreachable") {
			t.Fatalf("broadcast %v: %v", target, err)
		}
	})
	t.Run("IPv6", func(t *testing.T) {
		// 文档前缀（RFC 3849）不会有服务；没有 IPv6 路由的 Android 立即报告
		// 不可达，guest 应看到 Linux 对同一 ICMPv6 错误报告的错误。
		target := netip.MustParseAddrPort("[2001:db8::1]:80")
		_, err := net.DialTimeout("tcp", target.String(), time.Second)
		var want string
		switch {
		case errors.Is(err, unix.ENETUNREACH):
			want = (&tcpip.ErrNetworkUnreachable{}).String()
		case errors.Is(err, unix.EHOSTUNREACH), errors.Is(err, unix.EACCES), errors.Is(err, unix.EPERM):
			want = (&tcpip.ErrHostUnreachable{}).String()
		default:
			t.Skipf("Android 连接 %v: %v", target, err)
		}
		t.Logf("Android 连接 %v: %v", target, err)
		_, guest := newTestGateway(t)
		if _, err := gonet.DialContextTCP(testContext(t), guest, fullAddress(target), ipv6.ProtocolNumber); err == nil || !strings.Contains(err.Error(), want) {
			t.Fatalf("%v: %v，期望 %q", target, err, want)
		}
	})
}

func TestUDPMappingAndFiltering(t *testing.T) {
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			host, _ := hostNetwork(t, f.family)
			g, guest := newTestGateway(t)
			listen := func() *net.UDPConn {
				conn, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { _ = conn.Close() })
				_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
				return conn
			}
			first, second, stranger := listen(), listen(), listen()
			client, err := gonet.DialUDP(guest, nil, nil, f.protocol)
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
		})
	}
}

func TestEchoThroughGateway(t *testing.T) {
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			host, _ := hostNetwork(t, f.family)
			_, guest := newTestGateway(t)
			transport, request, reply := icmp.ProtocolNumber4, uint8(header.ICMPv4Echo), uint8(header.ICMPv4EchoReply)
			if f.family == &ipv6Family {
				transport, request, reply = icmp.ProtocolNumber6, uint8(header.ICMPv6EchoRequest), uint8(header.ICMPv6EchoReply)
			}
			var queue waiter.Queue
			endpoint, tcpErr := guest.NewEndpoint(transport, f.protocol, &queue)
			if tcpErr != nil {
				t.Fatal(tcpErr)
			}
			defer endpoint.Close()
			entry, readable := waiter.NewChannelEntry(waiter.ReadableEvents)
			queue.EventRegister(&entry)
			defer queue.EventUnregister(&entry)
			// ICMPv4 与 ICMPv6 的 echo 布局相同：类型、代码、校验和、标识符、序号。
			message := make([]byte, 8, 12)
			message[0] = request
			binary.BigEndian.PutUint16(message[6:], 7)
			message = append(message, "ping"...)
			to := tcpip.FullAddress{Addr: host}
			if _, err := endpoint.Write(bytes.NewReader(message), tcpip.WriteOptions{To: &to}); err != nil {
				t.Fatal(err)
			}
			var received bytes.Buffer
			for {
				result, err := endpoint.Read(&received, tcpip.ReadOptions{NeedRemoteAddr: true})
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
				answer := received.Bytes()
				if result.RemoteAddr.Addr != to.Addr || len(answer) != 12 || answer[0] != reply ||
					binary.BigEndian.Uint16(answer[6:]) != 7 || string(answer[8:]) != "ping" {
					t.Fatalf("应答 %x from %v", answer, result.RemoteAddr.Addr)
				}
				return
			}
		})
	}
}

func TestDNSAnswersAddressQueries(t *testing.T) {
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			_, guest := newTestGateway(t)
			conn, err := gonet.DialUDP(guest, nil, &tcpip.FullAddress{Addr: f.dns, Port: 53}, f.protocol)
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
			if reply := query(dnsmessage.TypeTXT); reply.Header.RCode != dnsmessage.RCodeSuccess || len(reply.Answers) != 0 {
				t.Fatalf("localhost TXT: %v", reply)
			}
		})
	}
}

// 网关栈不进入 checkpoint：它关闭的端点不能留在随内核保存的 dangling 集合里。
func TestClosedEndpointsAreNotSaved(t *testing.T) {
	_, guest := newTestGateway(t)
	conn, err := gonet.DialContextTCP(testContext(t), guest, tcpip.FullAddress{Addr: ipv4Family.dns, Port: 53}, ipv4.ProtocolNumber)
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
		if info := endpoint.Info().(*stack.TransportEndpointInfo); info.ID.Local.Addr() == ipv4Family.dns {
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
	host, _ := hostNetwork(t, &ipv4Family)
	guest := newGuestStack()
	defer guest.Destroy()
	g, err := Attach(guest, nil)
	if err != nil {
		t.Fatal(err)
	}
	server, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = server.Close() }()
	client, err := gonet.DialUDP(guest, nil, &tcpip.FullAddress{Addr: host, Port: uint16(server.LocalAddr().(*net.UDPAddr).Port)}, ipv4.ProtocolNumber)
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

func TestBridgeGatewayDNSLoopback(t *testing.T) {
	g, err := NewBridgeGateway()
	if err != nil {
		t.Fatal(err)
	}
	defer g.Close()
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			conn, err := gonet.DialUDP(g.Stack(), nil, &tcpip.FullAddress{Addr: f.dns, Port: 53}, f.protocol)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = conn.Close() }()
			msg := dnsmessage.Message{
				Header:    dnsmessage.Header{ID: 7, RecursionDesired: true},
				Questions: []dnsmessage.Question{{Name: dnsmessage.MustNewName("localhost."), Type: dnsmessage.TypeA, Class: dnsmessage.ClassINET}},
			}
			packed, err := msg.Pack()
			if err != nil {
				t.Fatal(err)
			}
			if _, err := conn.Write(packed); err != nil {
				t.Fatal(err)
			}
			_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
			buf := make([]byte, 512)
			n, err := conn.Read(buf)
			if err != nil {
				t.Fatal(err)
			}
			var reply dnsmessage.Message
			if err := reply.Unpack(buf[:n]); err != nil || reply.Header.ID != 7 || reply.Header.RCode != dnsmessage.RCodeSuccess {
				t.Fatalf("DNS 应答 %+v err=%v", reply, err)
			}
		})
	}
}

func TestMemLinkLargeTCPStream(t *testing.T) {
	loopback := netip.MustParseAddrPort("127.0.0.1:0")
	g, guest := newTestGateway(t, Port{Protocol: "tcp", Host: loopback, Guest: 8080})
	listener, err := gonet.ListenTCP(guest, tcpip.FullAddress{Port: 8080}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	const totalBytes = 4 << 20
	payload := bytes.Repeat([]byte("0123456789abcdef"), totalBytes/16)
	errCh := make(chan error, 1)
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			errCh <- err
			return
		}
		defer func() { _ = conn.Close() }()
		_, err = io.Copy(conn, conn)
		errCh <- err
	}()

	conn, err := net.DialTimeout("tcp", g.listeners[0].(net.Listener).Addr().String(), testTimeout)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	_ = conn.SetDeadline(time.Now().Add(testTimeout))
	writeErr := make(chan error, 1)
	go func() {
		_, err := conn.Write(payload)
		if err == nil {
			err = conn.(*net.TCPConn).CloseWrite()
		}
		writeErr <- err
	}()
	got, err := io.ReadAll(conn)
	if err != nil {
		t.Fatal(err)
	}
	if err := <-writeErr; err != nil {
		t.Fatal(err)
	}
	if err := <-errCh; err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, payload) {
		t.Fatalf("4 MiB echo mismatch: got %d bytes, want %d", len(got), len(payload))
	}
}
