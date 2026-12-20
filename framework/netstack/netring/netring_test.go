//go:build linux || android

package netring

import (
	"bytes"
	"crypto/sha256"
	"io"
	"net/netip"
	"sync"
	"testing"
	"time"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/arp"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

func TestOpenRejectsUnsealedMemFD(t *testing.T) {
	fd, err := unix.MemfdCreate("unsealed", unix.MFD_CLOEXEC|unix.MFD_ALLOW_SEALING)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	if err := unix.Ftruncate(fd, int64(abi.ControlSize+2*abi.MinRingSize)); err != nil {
		t.Fatal(err)
	}
	ev1, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(ev1) }()
	ev2, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(ev2) }()

	if _, err := Open(RingFDs{MemFD: fd, TxEventFD: ev1, RxEventFD: ev2}, RolePeer); err == nil {
		t.Fatal("Open accepted unsealed memfd")
	}
}

func TestChannelWrapMPSCAndShutdown(t *testing.T) {
	pair, err := NewPair(abi.MinRingSize)
	if err != nil {
		t.Fatal(err)
	}
	hostCh, err := Open(pair.Host, RoleHost)
	if err != nil {
		CloseFDs(pair.Host)
		CloseFDs(pair.Peer)
		t.Fatal(err)
	}
	peerCh, err := Open(pair.Peer, RolePeer)
	if err != nil {
		hostCh.Release()
		CloseFDs(pair.Peer)
		t.Fatal(err)
	}

	const producers = 4
	const perProducer = 200
	const payloadSize = 1500 // 4 * 200 * 1500 = 1.2 MiB > 128 KiB ring -> wraps ~10x
	wantTotal := producers * perProducer

	got := make(chan int, 1)
	go func() {
		count := 0
		for count < wantTotal {
			n, ok := hostCh.RecvBatch(32, func(hdr abi.FrameHeader, frame []byte) {
				if int(hdr.FrameLen) != payloadSize || len(frame) != payloadSize {
					t.Errorf("bad frame len %d/%d", hdr.FrameLen, len(frame))
				}
				count++
			})
			if !ok || n == 0 {
				break
			}
		}
		got <- count
	}()

	var wg sync.WaitGroup
	for p := range producers {
		wg.Add(1)
		go func(id byte) {
			defer wg.Done()
			payload := bytes.Repeat([]byte{id + 1}, payloadSize)
			for range perProducer {
				for !peerCh.SendFrame(abi.FrameHeader{FrameLen: payloadSize}, payload) {
					time.Sleep(100 * time.Microsecond)
				}
			}
		}(byte(p))
	}
	wg.Wait()

	select {
	case n := <-got:
		if n != wantTotal {
			t.Fatalf("received %d frames, want %d", n, wantTotal)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("timed out waiting for wrapped MPSC frames")
	}

	// Simulate abrupt peer shutdown: local Shutdown must wake idle RecvBatch promptly.
	idleDone := make(chan struct{})
	go func() {
		defer close(idleDone)
		hostCh.RecvBatch(16, func(abi.FrameHeader, []byte) {})
	}()
	time.Sleep(20 * time.Millisecond)
	hostCh.Shutdown()
	select {
	case <-idleDone:
	case <-time.After(3 * time.Second):
		t.Fatal("Shutdown did not wake blocked RecvBatch")
	}
	hostCh.Release()
	peerCh.Release()
}

func TestChannelLargeFrameWrapBackpressure(t *testing.T) {
	// 256 KiB ring fits only 3 full 65,014 B GSO super-frames, forcing frequent
	// ring wraps and concurrent full-ring backpressure across incremental Flushes.
	const (
		ringSize    = 256 << 10
		frameSize   = 65014
		producers   = 4
		perProducer = 80
	)
	pair, err := NewPair(ringSize)
	if err != nil {
		t.Fatal(err)
	}
	hostCh, err := Open(pair.Host, RoleHost)
	if err != nil {
		CloseFDs(pair.Host)
		CloseFDs(pair.Peer)
		t.Fatal(err)
	}
	peerCh, err := Open(pair.Peer, RolePeer)
	if err != nil {
		hostCh.Release()
		CloseFDs(pair.Peer)
		t.Fatal(err)
	}
	var recvWG sync.WaitGroup
	t.Cleanup(func() {
		peerCh.Shutdown()
		hostCh.Shutdown()
		recvWG.Wait()
		hostCh.Release()
		peerCh.Release()
	})

	wantTotal := producers * perProducer
	got := make(chan int, 1)
	recvWG.Add(1)
	go func() {
		defer recvWG.Done()
		count := 0
		for count < wantTotal {
			n, ok := hostCh.RecvBatch(defaultRecvBatch, func(hdr abi.FrameHeader, frame []byte) {
				if int(hdr.FrameLen) != frameSize || len(frame) != frameSize {
					t.Errorf("bad large frame len %d/%d", hdr.FrameLen, len(frame))
					return
				}
				tag := frame[0]
				if frame[frameSize/2] != tag || frame[frameSize-1] != tag {
					t.Errorf("corrupt large frame payload: head=%#x mid=%#x tail=%#x", tag, frame[frameSize/2], frame[frameSize-1])
					return
				}
				count++
			})
			if !ok || n == 0 {
				break
			}
		}
		got <- count
	}()

	var wg sync.WaitGroup
	for p := range producers {
		wg.Add(1)
		go func(id byte) {
			defer wg.Done()
			payload := bytes.Repeat([]byte{id + 0x11}, frameSize)
			hdr := abi.FrameHeader{FrameLen: frameSize, GSOSize: 1448, Flags: abi.FlagGSOTCPv4}
			for range perProducer {
				for !peerCh.SendFrameWait(hdr, payload) {
					time.Sleep(50 * time.Microsecond)
				}
			}
		}(byte(p))
	}
	wg.Wait()

	select {
	case n := <-got:
		if n != wantTotal {
			t.Fatalf("received %d large frames, want %d", n, wantTotal)
		}
	case <-time.After(15 * time.Second):
		t.Fatalf("timed out waiting for %d wrapped 64 KiB frames", wantTotal)
	}
}

func makeTestStack(tb testing.TB, ep stack.LinkEndpoint, ip4, ip6 string) *stack.Stack {
	tb.Helper()
	s := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol, ipv6.NewProtocol, arp.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{tcp.NewProtocolCUBIC, udp.NewProtocol},
	})
	tb.Cleanup(s.Destroy)
	if err := s.CreateNIC(1, ep); err != nil {
		tb.Fatalf("CreateNIC: %v", err)
	}
	p4 := netip.MustParsePrefix(ip4)
	p6 := netip.MustParsePrefix(ip6)
	for _, pa := range []tcpip.ProtocolAddress{
		{Protocol: ipv4.ProtocolNumber, AddressWithPrefix: p4},
		{Protocol: ipv6.ProtocolNumber, AddressWithPrefix: p6},
	} {
		if err := s.AddProtocolAddress(1, pa, stack.AddressProperties{}); err != nil {
			tb.Fatalf("AddProtocolAddress(%v): %v", pa.AddressWithPrefix, err)
		}
	}
	s.SetRouteTable([]tcpip.Route{
		{Destination: p4.Masked(), NIC: 1},
		{Destination: p6.Masked(), NIC: 1},
	})
	return s
}

func TestEndpointHostGSOStreamingV4AndV6(t *testing.T) {
	for _, hostGSO := range []bool{false, true} {
		name := "GVisorGSO"
		if hostGSO {
			name = "HostGSO64K"
		}
		t.Run(name, func(t *testing.T) {
			pair, err := NewPair(abi.DefaultRingSize)
			if err != nil {
				t.Fatal(err)
			}
			hostEP, err := NewEndpoint(Options{
				FDs:         pair.Host,
				Role:        RoleHost,
				MTU:         1500,
				LinkAddress: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x01"),
				HostGSO:     hostGSO,
			})
			if err != nil {
				CloseFDs(pair.Host)
				CloseFDs(pair.Peer)
				t.Fatal(err)
			}
			peerEP, err := NewEndpoint(Options{
				FDs:         pair.Peer,
				Role:        RolePeer,
				MTU:         1500,
				LinkAddress: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x02"),
				HostGSO:     hostGSO,
			})
			if err != nil {
				hostEP.Close()
				hostEP.Wait()
				CloseFDs(pair.Peer)
				t.Fatal(err)
			}
			sA := makeTestStack(t, hostEP, "172.30.0.1/24", "fd30::1/64")
			sB := makeTestStack(t, peerEP, "172.30.0.2/24", "fd30::2/64")

			for _, tc := range []struct {
				proto tcpip.NetworkProtocolNumber
				dst   netip.Addr
			}{
				{ipv4.ProtocolNumber, netip.MustParseAddr("172.30.0.2")},
				{ipv6.ProtocolNumber, netip.MustParseAddr("fd30::2")},
			} {
				verifyTCPTransfer(t, sA, sB, tc.proto, tc.dst, 4<<20)
			}
		})
	}
}

func verifyTCPTransfer(t *testing.T, clientStack, serverStack *stack.Stack, proto tcpip.NetworkProtocolNumber, dst netip.Addr, total int) {
	t.Helper()
	ln, err := gonet.ListenTCP(serverStack, tcpip.FullAddress{Addr: dst, Port: 9090}, proto)
	if err != nil {
		t.Fatalf("ListenTCP(%v): %v", dst, err)
	}
	defer func() { _ = ln.Close() }()

	gotHash := make(chan [32]byte, 1)
	gotErr := make(chan error, 1)
	go func() {
		conn, err := ln.Accept()
		if err != nil {
			gotErr <- err
			return
		}
		defer func() { _ = conn.Close() }()
		h := sha256.New()
		if _, err := io.Copy(h, conn); err != nil {
			gotErr <- err
			return
		}
		var sum [32]byte
		copy(sum[:], h.Sum(nil))
		gotHash <- sum
	}()

	conn, err := gonet.DialTCP(clientStack, tcpip.FullAddress{Addr: dst, Port: 9090}, proto)
	if err != nil {
		t.Fatalf("DialTCP(%v): %v", dst, err)
	}
	wantHash := sha256.New()
	chunk := make([]byte, 64*1024)
	for i := range chunk {
		chunk[i] = byte(i*31 + 7)
	}
	for rem := total; rem > 0; {
		n := min(len(chunk), rem)
		if _, err := conn.Write(chunk[:n]); err != nil {
			_ = conn.Close()
			t.Fatalf("Write(%v): %v", dst, err)
		}
		wantHash.Write(chunk[:n])
		rem -= n
	}
	_ = conn.Close()

	select {
	case err := <-gotErr:
		t.Fatalf("server(%v): %v", dst, err)
	case got := <-gotHash:
		var want [32]byte
		copy(want[:], wantHash.Sum(nil))
		if got != want {
			t.Fatalf("SHA-256 mismatch on %v transfer", dst)
		}
	case <-time.After(15 * time.Second):
		t.Fatalf("timed out transferring %d bytes to %v", total, dst)
	}
}

func BenchmarkChannelFrame64K(b *testing.B) {
	const frameSize = 65014
	pair, err := NewPair(abi.DefaultRingSize)
	if err != nil {
		b.Fatal(err)
	}
	hostCh, err := Open(pair.Host, RoleHost)
	if err != nil {
		CloseFDs(pair.Host)
		CloseFDs(pair.Peer)
		b.Fatal(err)
	}
	peerCh, err := Open(pair.Peer, RolePeer)
	if err != nil {
		hostCh.Release()
		CloseFDs(pair.Peer)
		b.Fatal(err)
	}

	var recvWG sync.WaitGroup
	recvWG.Add(1)
	go func() {
		defer recvWG.Done()
		for {
			_, ok := hostCh.RecvBatch(defaultRecvBatch, func(abi.FrameHeader, []byte) {})
			if !ok {
				return
			}
		}
	}()
	b.Cleanup(func() {
		peerCh.Shutdown()
		hostCh.Shutdown()
		recvWG.Wait()
		hostCh.Release()
		peerCh.Release()
	})

	payload := bytes.Repeat([]byte{0x5a}, frameSize)
	hdr := abi.FrameHeader{FrameLen: frameSize, GSOSize: 1448, Flags: abi.FlagGSOTCPv4}
	b.SetBytes(frameSize)
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		if !peerCh.SendFrameWait(hdr, payload) {
			b.Fatal("SendFrameWait failed")
		}
	}
	b.StopTimer()
}

func benchEndpointHostGSO(b *testing.B, streams int) {
	const chunkSize = 64 << 10
	pair, err := NewPair(abi.DefaultRingSize)
	if err != nil {
		b.Fatal(err)
	}
	hostEP, err := NewEndpoint(Options{
		FDs:         pair.Host,
		Role:        RoleHost,
		MTU:         1500,
		LinkAddress: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x01"),
		HostGSO:     true,
	})
	if err != nil {
		CloseFDs(pair.Host)
		CloseFDs(pair.Peer)
		b.Fatal(err)
	}
	peerEP, err := NewEndpoint(Options{
		FDs:         pair.Peer,
		Role:        RolePeer,
		MTU:         1500,
		LinkAddress: tcpip.LinkAddress("\x02\x00\x00\x00\x00\x02"),
		HostGSO:     true,
	})
	if err != nil {
		hostEP.Close()
		hostEP.Wait()
		CloseFDs(pair.Peer)
		b.Fatal(err)
	}
	sA := makeTestStack(b, hostEP, "172.30.0.1/24", "fd30::1/64")
	sB := makeTestStack(b, peerEP, "172.30.0.2/24", "fd30::2/64")

	dst := netip.MustParseAddr("172.30.0.2")
	ln, err := gonet.ListenTCP(sB, tcpip.FullAddress{Addr: dst, Port: 9190}, ipv4.ProtocolNumber)
	if err != nil {
		b.Fatal(err)
	}
	b.Cleanup(func() { _ = ln.Close() })

	var srvWG sync.WaitGroup
	conns := make([]*gonet.TCPConn, streams)
	for i := range streams {
		srvWG.Add(1)
		go func() {
			defer srvWG.Done()
			conn, acceptErr := ln.Accept()
			if acceptErr != nil {
				return
			}
			defer func() { _ = conn.Close() }()
			_, _ = io.Copy(io.Discard, conn)
		}()
		c, dialErr := gonet.DialTCP(sA, tcpip.FullAddress{Addr: dst, Port: 9190}, ipv4.ProtocolNumber)
		if dialErr != nil {
			b.Fatal(dialErr)
		}
		conns[i] = c
	}

	payload := make([]byte, chunkSize)
	b.SetBytes(int64(chunkSize * streams))
	b.ReportAllocs()
	b.ResetTimer()
	var txWG sync.WaitGroup
	for _, c := range conns {
		txWG.Add(1)
		go func(conn *gonet.TCPConn) {
			defer txWG.Done()
			for range b.N {
				if _, werr := conn.Write(payload); werr != nil {
					return
				}
			}
		}(c)
	}
	txWG.Wait()
	b.StopTimer()
	for _, c := range conns {
		_ = c.Close()
	}
	srvWG.Wait()
}

func BenchmarkEndpointHostGSO64K1s(b *testing.B) { benchEndpointHostGSO(b, 1) }
func BenchmarkEndpointHostGSO64K4s(b *testing.B) { benchEndpointHostGSO(b, 4) }
