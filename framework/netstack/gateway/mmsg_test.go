//go:build linux || android

package gateway

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"runtime"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

func TestSockaddrEncodeDecodeRoundTrip(t *testing.T) {
	cases := []netip.AddrPort{
		netip.MustParseAddrPort("192.0.2.1:5353"),
		netip.MustParseAddrPort("127.0.0.1:0"),
		netip.MustParseAddrPort("[2001:db8::42]:443"),
		netip.MustParseAddrPort("[::1]:65535"),
	}
	var raw [sockaddrStorageSize]byte
	for _, want := range cases {
		n := encodeSockaddr(&raw, want)
		got, ok := decodeSockaddr(raw[:n])
		if !ok || got != want {
			t.Fatalf("roundtrip %v: got (%v, %v)", want, got, ok)
		}
	}
	// 双栈 IPv6 socket 上的 IPv4 映射地址应解映射为纯 IPv4。
	mapped := netip.AddrPortFrom(netip.AddrFrom16([16]byte{0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 2, 1}), 8443)
	n := encodeSockaddr(&raw, mapped)
	if got, ok := decodeSockaddr(raw[:n]); !ok || got != netip.MustParseAddrPort("10.0.2.1:8443") {
		t.Fatalf("mapped IPv4 decode: got (%v, %v)", got, ok)
	}
	if _, ok := decodeSockaddr(nil); ok {
		t.Fatal("empty sockaddr should fail")
	}
	if _, ok := decodeSockaddr(make([]byte, 4)); ok {
		t.Fatal("unknown family should fail")
	}
}

func listenTestUDP(t *testing.T, host netip.Addr) *net.UDPConn {
	t.Helper()
	conn, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.AddrPortFrom(host, 0)))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	TuneUDPSocketBuffers(conn)
	_ = conn.SetReadDeadline(time.Now().Add(testTimeout))
	return conn
}

func TestUDPBurstSendAndRecvMMsg(t *testing.T) {
	const burstCount = 64
	for _, f := range testFamilies {
		t.Run(f.name, func(t *testing.T) {
			host, _ := hostNetwork(t, f.family)
			g, guest := newTestGateway(t)
			server, stranger := listenTestUDP(t, host), listenTestUDP(t, host)

			client, err := gonet.DialUDP(guest, nil, nil, f.protocol)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = client.Close() }()

			// 1. Guest 连续发送 64 个突发包，触发 sendmmsg 合批路径。
			for i := range burstCount {
				if _, err := client.WriteTo([]byte(fmt.Sprintf("req-%03d", i)), server.LocalAddr()); err != nil {
					t.Fatalf("client write %d: %v", i, err)
				}
			}

			buf := make([]byte, 128)
			seenReq := make(map[string]bool, burstCount)
			var natSource netip.AddrPort
			for range burstCount {
				n, from, err := server.ReadFromUDPAddrPort(buf)
				if err != nil {
					t.Fatalf("server read (%d/%d): %v", len(seenReq), burstCount, err)
				}
				natSource = from
				seenReq[string(buf[:n])] = true
			}
			if len(seenReq) != burstCount {
				t.Fatalf("received %d unique requests, want %d", len(seenReq), burstCount)
			}

			// 2. 宿主侧混入陌生源干扰并突发回包 64 条，验证 recvmmsg 批量接收与 RFC 4787 过滤。
			if _, err := stranger.WriteToUDPAddrPort([]byte("intruder"), natSource); err != nil {
				t.Fatal(err)
			}
			for i := range burstCount {
				if _, err := server.WriteToUDPAddrPort([]byte(fmt.Sprintf("rep-%03d", i)), natSource); err != nil {
					t.Fatalf("server write %d: %v", i, err)
				}
			}

			_ = client.SetReadDeadline(time.Now().Add(testTimeout))
			seenRep := make(map[string]bool, burstCount)
			for len(seenRep) < burstCount {
				n, from, err := client.ReadFrom(buf)
				if err != nil {
					t.Fatalf("client read (%d/%d): %v", len(seenRep), burstCount, err)
				}
				if from.String() != server.LocalAddr().String() {
					t.Fatalf("unexpected source %v, want %v", from, server.LocalAddr())
				}
				if got := string(buf[:n]); got == "intruder" {
					t.Fatal("stranger packet bypassed RFC 4787 filter")
				} else {
					seenRep[got] = true
				}
			}
			if g.sockets.Load() != 1 {
				t.Fatalf("Android socket count = %d, want 1", g.sockets.Load())
			}
		})
	}
}

func TestSendMMsgSkipsPerDestFailure(t *testing.T) {
	dst, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = dst.Close() }()
	_ = dst.SetReadDeadline(time.Now().Add(testTimeout))
	dstAddr := dst.LocalAddr().(*net.UDPAddr).AddrPort()

	fd, err := unix.Socket(unix.AF_INET, unix.SOCK_DGRAM|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, unix.IPPROTO_UDP)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()

	batch := sendBatchPool.Get().(*mmsgSendBatch)
	defer sendBatchPool.Put(batch)
	items := []queuedDatagram{
		{to: dstAddr, data: []byte("first")},
		// 未开 SO_BROADCAST 向受限广播发包在 Linux 上稳定返回 EACCES，验证不连带丢弃第三包。
		{to: netip.MustParseAddrPort("255.255.255.255:9"), data: []byte("bad")},
		{to: dstAddr, data: []byte("third")},
	}
	var failures [mmsgBatchSize]sendFailure
	failed := batch.send(fd, items, failures[:])
	if _, ok := unreachableReason(failures[0].errno); failed != 1 || failures[0].idx != 1 || !ok {
		t.Fatalf("failures = %+v (count=%d), want idx=1 unreachable errno", failures[:failed], failed)
	}
	for i := range items {
		if batch.iovs[i].Base != nil {
			t.Fatalf("iovs[%d].Base not cleared after send", i)
		}
	}
	buf := make([]byte, 32)
	got := make([]string, 0, 2)
	for range 2 {
		n, _, err := dst.ReadFromUDPAddrPort(buf)
		if err != nil {
			t.Fatalf("read valid packet %d: %v", len(got), err)
		}
		got = append(got, string(buf[:n]))
	}
	if got[0] != "first" || got[1] != "third" {
		t.Fatalf("received %v, want [first third]", got)
	}
}

func TestPublishedUDPBurstThroughBatchReader(t *testing.T) {
	const burstCount = 64
	loopback := netip.MustParseAddrPort("127.0.0.1:0")
	g, guest := newTestGateway(t, Port{Protocol: "udp", Host: loopback, Guest: 9001})

	server, err := gonet.DialUDP(guest, &tcpip.FullAddress{Port: 9001}, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = server.Close() }()

	done := make(chan error, 1)
	go func() {
		buf := make([]byte, 128)
		_ = server.SetReadDeadline(time.Now().Add(testTimeout))
		for range burstCount {
			n, from, err := server.ReadFrom(buf)
			if err != nil {
				done <- err
				return
			}
			if _, err := server.WriteTo(buf[:n], from); err != nil {
				done <- err
				return
			}
		}
		done <- nil
	}()

	client, err := net.DialUDP("udp", nil, g.listeners[0].(*net.UDPConn).LocalAddr().(*net.UDPAddr))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = client.Close() }()
	TuneUDPSocketBuffers(client)
	_ = client.SetDeadline(time.Now().Add(testTimeout))

	for i := range burstCount {
		var msg [4]byte
		binary.BigEndian.PutUint32(msg[:], uint32(i))
		if _, err := client.Write(msg[:]); err != nil {
			t.Fatalf("client write %d: %v", i, err)
		}
	}
	seen := make(map[uint32]bool, burstCount)
	buf := make([]byte, 32)
	for len(seen) < burstCount {
		n, err := client.Read(buf)
		if err != nil {
			t.Fatalf("client read (%d/%d): %v", len(seen), burstCount, err)
		}
		if n != 4 {
			t.Fatalf("unexpected reply size %d", n)
		}
		seen[binary.BigEndian.Uint32(buf[:4])] = true
	}
	if err := <-done; err != nil {
		t.Fatalf("guest UDP server: %v", err)
	}
}

func TestUDPBatchReaderCloseWakeup(t *testing.T) {
	conn, err := net.ListenUDP("udp", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	reader := NewUDPBatchReader(conn, nil)
	errCh := make(chan error, 1)
	go func() {
		errCh <- reader(func(UDPPacket) {})
	}()
	time.Sleep(20 * time.Millisecond)
	_ = conn.Close()
	select {
	case err := <-errCh:
		if !errors.Is(err, net.ErrClosed) {
			t.Fatalf("close error = %v, want net.ErrClosed", err)
		}
	case <-time.After(testTimeout):
		t.Fatal("NewUDPBatchReader did not wake on Close")
	}
}

func TestMemLinkBackpressureAndCloseWakeup(t *testing.T) {
	a, b := newMemLinkPair(mtu)
	defer a.Close()

	makePkt := func() stack.PacketBufferList {
		var list stack.PacketBufferList
		pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{Payload: stack.PacketBufferOptions{}.Payload})
		pkt.NetworkProtocolNumber = header.IPv4ProtocolNumber
		list.PushBack(pkt)
		return list
	}
	// 填满接收队列而不启动消费协程。
	for i := range memLinkQueueSize {
		list := makePkt()
		n, err := a.WritePackets(list)
		list.DecRef()
		if err != nil || n != 1 {
			t.Fatalf("fill %d: n=%d err=%v", i, n, err)
		}
	}
	// 队列满时在未消费情况下应于背压超时后返回 ErrNoBufferSpace。
	overflow := makePkt()
	n, err := a.WritePackets(overflow)
	overflow.DecRef()
	if n != 0 {
		t.Fatalf("overflow n=%d, want 0", n)
	}
	if _, ok := err.(*tcpip.ErrNoBufferSpace); !ok {
		t.Fatalf("overflow err=%v, want ErrNoBufferSpace", err)
	}

	// 关闭链路应立即唤醒背压等待中的写者而不发生 panic。
	done := make(chan tcpip.Error, 1)
	go func() {
		list := makePkt()
		_, writeErr := a.WritePackets(list)
		list.DecRef()
		done <- writeErr
	}()
	time.Sleep(time.Millisecond)
	b.Close()
	select {
	case writeErr := <-done:
		if writeErr != nil {
			t.Fatalf("write during close returned %v, want nil", writeErr)
		}
	case <-time.After(testTimeout):
		t.Fatal("WritePackets did not wake on Close")
	}
}

// Verify TTL cmsg parsing continues to work with real IP_RECVTTL sockets via recvmmsg.
func TestRecvMMsgPreservesTTL(t *testing.T) {
	fd, err := unix.Socket(unix.AF_INET, unix.SOCK_DGRAM|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, unix.IPPROTO_UDP)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	if err := unix.SetsockoptInt(fd, unix.IPPROTO_IP, unix.IP_RECVTTL, 1); err != nil {
		t.Fatal(err)
	}
	if err := unix.Bind(fd, &unix.SockaddrInet4{Addr: [4]byte{127, 0, 0, 1}}); err != nil {
		t.Fatal(err)
	}
	sa, err := unix.Getsockname(fd)
	if err != nil {
		t.Fatal(err)
	}
	port := sa.(*unix.SockaddrInet4).Port

	sender, err := net.DialUDP("udp4", nil, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: port})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = sender.Close() }()
	rawSender, err := sender.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var optErr error
	if err := rawSender.Control(func(sfd uintptr) {
		optErr = unix.SetsockoptInt(int(sfd), unix.IPPROTO_IP, unix.IP_TTL, 42)
	}); err != nil || optErr != nil {
		t.Fatalf("set IP_TTL: %v / %v", err, optErr)
	}
	if _, err := sender.Write([]byte("ttl-check")); err != nil {
		t.Fatal(err)
	}

	batch := getRecvBatch()
	defer putRecvBatch(batch)
	deadline := time.Now().Add(testTimeout)
	for {
		n, errno := batch.recv(fd)
		if errno == unix.EAGAIN || errno == unix.EWOULDBLOCK {
			if time.Now().After(deadline) {
				t.Fatal("timed out waiting for datagram")
			}
			time.Sleep(time.Millisecond)
			continue
		}
		if errno != 0 || n != 1 {
			t.Fatalf("recv: n=%d errno=%v", n, errno)
		}
		if got := string(batch.payload(0)); got != "ttl-check" {
			t.Fatalf("payload=%q, want ttl-check", got)
		}
		if ttl := receivedTTL(batch.oob(0)); ttl != 41 {
			t.Fatalf("receivedTTL=%d, want 41 (42 - 1)", ttl)
		}
		return
	}
}

func countResidentPages(t *testing.T, mem []byte) int {
	t.Helper()
	if recvPageSize <= 0 || len(mem) == 0 {
		return 0
	}
	pages := (len(mem) + recvPageSize - 1) / recvPageSize
	vec := make([]byte, pages)
	// SAFETY: mem is page-aligned mmap storage and vec has one byte per page.
	_, _, errno := unix.Syscall(
		unix.SYS_MINCORE,
		uintptr(unsafe.Pointer(&mem[0])),
		uintptr(len(mem)),
		uintptr(unsafe.Pointer(&vec[0])),
	)
	runtime.KeepAlive(mem)
	runtime.KeepAlive(vec)
	if errno != 0 {
		t.Skipf("mincore unavailable: %v", errno)
	}
	resident := 0
	for _, b := range vec {
		if b&1 != 0 {
			resident++
		}
	}
	return resident
}

func TestRecvMMsgLargeDatagramAndLazyPages(t *testing.T) {
	rx, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = rx.Close() }()
	TuneUDPSocketBuffers(rx)
	tx, err := net.DialUDP("udp4", nil, rx.LocalAddr().(*net.UDPAddr))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Close() }()
	TuneUDPSocketBuffers(tx)

	// 1. Fresh demand-paged batch faults zero pages before receiving.
	batch := recvBatchPool.New().(*mmsgRecvBatch)
	if !batch.mmapped {
		t.Fatal("expected mmapped receive batch")
	}
	if got := countResidentPages(t, batch.data); got != 0 {
		t.Fatalf("fresh batch resident pages = %d, want 0", got)
	}

	raw, err := rx.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	recvOne := func(want []byte) {
		t.Helper()
		if _, err := tx.Write(want); err != nil {
			t.Fatalf("write %d bytes: %v", len(want), err)
		}
		var n int
		var recvErr unix.Errno
		if err := raw.Read(func(fd uintptr) bool {
			n, recvErr = batch.recv(int(fd))
			return recvErr != unix.EAGAIN && recvErr != unix.EWOULDBLOCK
		}); err != nil || recvErr != 0 || n != 1 {
			t.Fatalf("recv %d bytes: n=%d err=%v errno=%v", len(want), n, err, recvErr)
		}
		if got := batch.payload(0); !bytes.Equal(got, want) {
			t.Fatalf("payload len=%d, want len=%d (truncated or corrupted)", len(got), len(want))
		}
	}

	// 2. Small packet faults only page 0 of slot 0 (zero tail pages, zero other slots).
	small := bytes.Repeat([]byte{0x42}, 1200)
	recvOne(small)
	if got := countResidentPages(t, batch.data); got != 1 {
		t.Fatalf("resident pages after 1200B packet = %d, want 1", got)
	}
	if batch.oversizedMask != 0 {
		t.Fatalf("oversizedMask = %#x after 1200B packet, want 0", batch.oversizedMask)
	}

	// 3. Oversized 4 KiB and 60 KiB UDP datagrams arrive intact without truncation,
	// and putRecvBatch releases tail pages via MADV_DONTNEED.
	for _, size := range []int{4096, 60000} {
		large := make([]byte, size)
		for i := range large {
			large[i] = byte(i*31 + 7)
		}
		recvOne(large)
		if recvPageSize < recvSlotStride && size > recvPageSize && batch.oversizedMask != 1 {
			t.Fatalf("oversizedMask = %#x after %dB packet, want 0x1", batch.oversizedMask, size)
		}
		batch.releaseOversizedPages()
		if batch.oversizedMask != 0 {
			t.Fatalf("oversizedMask not cleared by releaseOversizedPages: %#x", batch.oversizedMask)
		}
		if recvPageSize < recvSlotStride {
			tail := batch.data[recvPageSize:recvSlotStride]
			if got := countResidentPages(t, tail); got != 0 {
				t.Fatalf("tail pages still resident after releaseOversizedPages (%dB): %d", size, got)
			}
		}
	}
	putRecvBatch(batch)
}

func BenchmarkRecvBatchColdAlloc(b *testing.B) {
	b.ReportAllocs()
	for range b.N {
		batch := recvBatchPool.New().(*mmsgRecvBatch)
		_ = batch
	}
}

func BenchmarkRecvMMsgLoopbackBurst(b *testing.B) {
	rx, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = rx.Close() }()
	TuneUDPSocketBuffers(rx)
	tx, err := net.DialUDP("udp4", nil, rx.LocalAddr().(*net.UDPAddr))
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = tx.Close() }()
	TuneUDPSocketBuffers(tx)

	reader := NewUDPBatchReader(rx, nil)
	payload := make([]byte, 1200)
	b.SetBytes(int64(len(payload) * mmsgBatchSize))
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		for range mmsgBatchSize {
			if _, err := tx.Write(payload); err != nil {
				b.Fatal(err)
			}
		}
		got := 0
		for got < mmsgBatchSize {
			if err := reader(func(UDPPacket) { got++ }); err != nil {
				b.Fatal(err)
			}
		}
	}
}
