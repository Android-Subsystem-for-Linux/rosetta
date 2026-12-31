package gobindrt

import (
	"bytes"
	"encoding/binary"
	"strings"
	"sync"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/unix"
)

type decodedEvent struct {
	kind     uint32
	aux      int32
	id       int64
	argA     int64
	argB     int64
	dataAddr uintptr
	pinID    int64
	dataLen  int32
	flags    uint32
	inline   []byte
}

func parseEventBatch(t *testing.T, buf []byte) []decodedEvent {
	t.Helper()
	var out []decodedEvent
	off := 0
	for off < len(buf) {
		if off+EventHeaderSize > len(buf) {
			t.Fatalf("truncated event header at off=%d len=%d", off, len(buf))
		}
		hdr := buf[off : off+EventHeaderSize]
		ev := decodedEvent{
			kind:     binary.NativeEndian.Uint32(hdr[0:4]),
			aux:      int32(binary.NativeEndian.Uint32(hdr[4:8])),
			id:       int64(binary.NativeEndian.Uint64(hdr[8:16])),
			argA:     int64(binary.NativeEndian.Uint64(hdr[16:24])),
			argB:     int64(binary.NativeEndian.Uint64(hdr[24:32])),
			dataAddr: uintptr(binary.NativeEndian.Uint64(hdr[32:40])),
			pinID:    int64(binary.NativeEndian.Uint64(hdr[40:48])),
			dataLen:  int32(binary.NativeEndian.Uint32(hdr[48:52])),
			flags:    binary.NativeEndian.Uint32(hdr[52:56]),
		}
		off += EventHeaderSize
		if ev.flags&FlagInline != 0 {
			padded := alignUp8(int(ev.dataLen))
			if off+padded > len(buf) {
				t.Fatalf("truncated inline payload at off=%d need=%d len=%d", off, padded, len(buf))
			}
			ev.inline = bytes.Clone(buf[off : off+int(ev.dataLen)])
			for i := int(ev.dataLen); i < padded; i++ {
				if buf[off+i] != 0 {
					t.Fatalf("non-zero alignment padding byte at +%d: %#x", i, buf[off+i])
				}
			}
			off += padded
		}
		out = append(out, ev)
	}
	return out
}

func readPinnedBytes(addr uintptr, length int32) []byte {
	if addr == 0 || length <= 0 {
		return nil
	}
	// SAFETY: addr comes from an active Go pin owned by this test until ReleasePin/ack.
	// Use reflect/unsafe via pointer-sized indirection from the active pin entry in tests.
	pinMu.Lock()
	defer pinMu.Unlock()
	for _, e := range pins {
		if len(e.keepBytes) > 0 && uintptr(unsafe.Pointer(unsafe.SliceData(e.keepBytes))) == addr {
			return bytes.Clone(e.keepBytes[:length])
		}
		if len(e.keepStr) > 0 && uintptr(unsafe.Pointer(unsafe.StringData(e.keepStr))) == addr {
			return []byte(e.keepStr[:length])
		}
	}
	return nil
}

func activePinCount() int {
	pinMu.Lock()
	defer pinMu.Unlock()
	return len(pins)
}

func isFDReadable(t *testing.T, fd int) bool {
	t.Helper()
	pfds := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	n, err := unix.Poll(pfds, 0)
	if err != nil {
		t.Fatalf("unix.Poll(fd=%d): %v", fd, err)
	}
	return n > 0 && (pfds[0].Revents&unix.POLLIN) != 0
}

func initEventsForTest(t *testing.T) int {
	t.Helper()
	ShutdownEvents()
	fd := InitEvents()
	if fd < 0 {
		t.Fatalf("InitEvents() returned %d", fd)
	}
	t.Cleanup(func() {
		ShutdownEvents()
		_ = unix.Close(int(fd))
	})
	return int(fd)
}

func TestEventsUninitializedAndShutdown(t *testing.T) {
	buf := make([]byte, 4096)

	// Uninitialized state (qWake == nil, qShutdown == false) reports uninitialized reason.
	qMu.Lock()
	qShutdown = false
	qMu.Unlock()
	if st, _, msg := InvokeKotlinSyncScalar(1, 1, 0, nil, 0); st != StatusError || msg != eventsUninitializedMsg {
		t.Fatalf("uninitialized scalar: (%d, %q), want %q", st, msg, eventsUninitializedMsg)
	}
	if err := InvokeKotlinAsync(1, 1, 1, 0, nil, 0); err == nil || err.Error() != eventsUninitializedMsg {
		t.Fatalf("uninitialized async err=%v, want %q", err, eventsUninitializedMsg)
	}

	ShutdownEvents()
	SendGoDone(1, StatusOK, 0, []byte("dropped"))
	SendGoDoneString(2, StatusOK, "dropped")
	SendGoDoneOwned(3, []byte("dropped-owned"))
	CancelKotlin(4)
	DropKotlinHandle(5)
	DropKotlinHandle(0)

	if got := activePinCount(); got != 0 {
		t.Fatalf("shutdown SendGoDoneOwned leaked pins: %d", got)
	}
	if st, _, msg := InvokeKotlinSyncScalar(1, 1, 0, nil, 0); st != StatusError || msg != eventsShutdownMsg {
		t.Fatalf("shutdown scalar: (%d, %q), want %q", st, msg, eventsShutdownMsg)
	}
	if st, data := InvokeKotlinSyncBytes(1, 1, 0, nil, 0); st != StatusError || string(data) != eventsShutdownMsg {
		t.Fatalf("shutdown bytes: (%d, %q), want %q", st, data, eventsShutdownMsg)
	}
	if st, s := InvokeKotlinSyncString(1, 1, 0, nil, 0); st != StatusError || s != eventsShutdownMsg {
		t.Fatalf("shutdown string: (%d, %q), want %q", st, s, eventsShutdownMsg)
	}
	if err := InvokeKotlinAsync(1, 1, 1, 0, nil, 0); err == nil || err.Error() != eventsShutdownMsg {
		t.Fatalf("shutdown InvokeKotlinAsync err=%v, want %q", err, eventsShutdownMsg)
	}
	if n := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), nil, 0); n != -1 {
		t.Fatalf("DrainEvents after shutdown = %d, want -1", n)
	}
}

func TestEventHeaderLayoutAndInlinePinBoundaries(t *testing.T) {
	initEventsForTest(t)
	buf := make([]byte, 65536)

	SendGoDone(10, StatusOK, 0x123456789ABCDEF, nil)
	SendGoDone(11, StatusOK, 0, []byte{0xAA})
	inlineMax := makePattern(EventInlineMax)
	SendGoDone(12, StatusOK, 0, inlineMax)
	pinMin := makePattern(EventInlineMax + 1)
	SendGoDone(13, StatusOK, 0, pinMin)
	bigStr := strings.Repeat("x", EventInlineMax+17)
	SendGoDoneString(14, StatusError, bigStr)
	CancelKotlin(15)
	DropKotlinHandle(16)

	// Pooled AcquireWriter slice in (EventInlineMax, FrameSize] released immediately before drain.
	w, relW := AcquireWriter()
	w.WriteBytes(makePattern(EventInlineMax + 1)) // 4 + 4081 = 4085 <= 4096
	expectedPooled := bytes.Clone(w.Bytes())
	SendGoDone(17, StatusOK, 0, w.Bytes())
	relW()

	n := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), nil, 0)
	if n <= 0 {
		t.Fatalf("DrainEvents returned %d", n)
	}
	evs := parseEventBatch(t, buf[:n])
	if len(evs) != 8 {
		t.Fatalf("drained %d events, want 8", len(evs))
	}
	if evs[0].kind != EventGoDone || evs[0].aux != StatusOK || evs[0].id != 10 || evs[0].argA != 0x123456789ABCDEF || evs[0].flags != 0 {
		t.Fatalf("event[0] mismatch: %+v", evs[0])
	}
	if evs[1].flags != FlagInline || evs[1].dataLen != 1 || !bytes.Equal(evs[1].inline, []byte{0xAA}) {
		t.Fatalf("event[1] 1B inline mismatch: %+v", evs[1])
	}
	if evs[2].flags != FlagInline || evs[2].dataLen != int32(EventInlineMax) || !bytes.Equal(evs[2].inline, inlineMax) {
		t.Fatalf("event[2] 4080B inline mismatch: flags=%d len=%d", evs[2].flags, evs[2].dataLen)
	}
	if evs[3].flags != FlagGoPin || evs[3].pinID == 0 || !bytes.Equal(readPinnedBytes(evs[3].dataAddr, evs[3].dataLen), pinMin) {
		t.Fatalf("event[3] 4081B pin mismatch: flags=%d pinID=%d", evs[3].flags, evs[3].pinID)
	}
	if evs[4].flags != FlagGoPin || evs[4].aux != StatusError || string(readPinnedBytes(evs[4].dataAddr, evs[4].dataLen)) != bigStr {
		t.Fatalf("event[4] large string pin mismatch: flags=%d aux=%d", evs[4].flags, evs[4].aux)
	}
	if evs[5].kind != EventCancelKt || evs[5].id != 15 || evs[6].kind != EventDropKtHandle || evs[6].id != 16 {
		t.Fatalf("cancel/drop mismatch: %+v %+v", evs[5], evs[6])
	}
	if evs[7].flags != FlagGoPin || !bytes.Equal(readPinnedBytes(evs[7].dataAddr, evs[7].dataLen), expectedPooled) {
		t.Fatalf("event[7] pooled AcquireWriter snapshot corrupted after release")
	}

	acks := []int64{evs[3].pinID, evs[4].pinID, evs[7].pinID}
	if got := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), unsafe.Pointer(&acks[0]), int32(len(acks))); got != 0 {
		t.Fatalf("empty drain with acks = %d, want 0", got)
	}
	if got := activePinCount(); got != 0 {
		t.Fatalf("activePinCount after ack = %d, want 0", got)
	}
}

func TestStaticStringPinAndInlineDeferral(t *testing.T) {
	initEventsForTest(t)

	// Tiny buffer forces a static read-only string literal onto the Pinner path (must not panic).
	const staticLiteral = "static-rodata-string-payload-longer-than-tiny-buffer-cap"
	SendGoDoneString(1, StatusOK, staticLiteral)
	tiny := make([]byte, EventHeaderSize)
	n := DrainEvents(unsafe.Pointer(&tiny[0]), int32(len(tiny)), nil, 0)
	if n != EventHeaderSize {
		t.Fatalf("tiny buffer drain = %d, want %d", n, EventHeaderSize)
	}
	evs := parseEventBatch(t, tiny[:n])
	if len(evs) != 1 || evs[0].flags != FlagGoPin || string(readPinnedBytes(evs[0].dataAddr, evs[0].dataLen)) != staticLiteral {
		t.Fatalf("static string pin mismatch: %+v", evs)
	}
	ReleasePin(evs[0].pinID)

	// Second <=4080B payload that overflows remaining space defers to next batch so it still inlines.
	SendGoDone(2, StatusOK, 0, makePattern(64))
	SendGoDone(3, StatusOK, 0, makePattern(64))
	small := make([]byte, (EventHeaderSize+64)+32)
	n1 := DrainEvents(unsafe.Pointer(&small[0]), int32(len(small)), nil, 0)
	evs1 := parseEventBatch(t, small[:n1])
	if len(evs1) != 1 || evs1[0].id != 2 || evs1[0].flags != FlagInline {
		t.Fatalf("batch 1 mismatch: %+v", evs1)
	}
	n2 := DrainEvents(unsafe.Pointer(&small[0]), int32(len(small)), nil, 0)
	evs2 := parseEventBatch(t, small[:n2])
	if len(evs2) != 1 || evs2[0].id != 3 || evs2[0].flags != FlagInline {
		t.Fatalf("batch 2 mismatch: %+v", evs2)
	}
	if activePinCount() != 0 {
		t.Fatalf("activePinCount = %d, want 0", activePinCount())
	}
}

func TestEventCoalescingAndLTDrainResetUnderLock(t *testing.T) {
	fd := initEventsForTest(t)
	dup2 := InitEvents()
	if dup2 < 0 || int(dup2) == fd {
		t.Fatalf("idempotent InitEvents() returned %d (first=%d)", dup2, fd)
	}
	defer func() { _ = unix.Close(int(dup2)) }()

	if isFDReadable(t, fd) {
		t.Fatal("wake fd must not be readable before enqueue")
	}
	for i := range 25 {
		SendGoDone(int64(i+1), StatusOK, int64(i), nil)
	}
	if !isFDReadable(t, fd) {
		t.Fatal("wake fd must be readable after enqueue")
	}

	// Partial drain leaves queue non-empty, so LT wake fd must remain readable.
	partialBuf := make([]byte, EventHeaderSize*10)
	n1 := DrainEvents(unsafe.Pointer(&partialBuf[0]), int32(len(partialBuf)), nil, 0)
	if n1 != EventHeaderSize*10 {
		t.Fatalf("partial drain = %d, want %d", n1, EventHeaderSize*10)
	}
	if !isFDReadable(t, fd) {
		t.Fatal("wake fd was reset while queue still had pending events")
	}

	// Draining remaining events empties queue and must reset wake fd under qMu.
	restBuf := make([]byte, EventHeaderSize*20)
	n2 := DrainEvents(unsafe.Pointer(&restBuf[0]), int32(len(restBuf)), nil, 0)
	if n2 != EventHeaderSize*15 {
		t.Fatalf("remaining drain = %d, want %d", n2, EventHeaderSize*15)
	}
	if isFDReadable(t, fd) {
		t.Fatal("wake fd remained readable after draining queue empty")
	}

	// Re-arming after reset must immediately make wake fd readable again.
	SendGoDone(99, StatusOK, 99, nil)
	if !isFDReadable(t, fd) {
		t.Fatal("wake fd failed to re-arm after drainReset")
	}

	// Ack-only flush (buf=nil, capBytes=0) releases pins without consuming events or clearing wake fd.
	pinID, _, _ := PinBytes(makePattern(64))
	acks := []int64{pinID}
	if n := DrainEvents(nil, 0, unsafe.Pointer(&acks[0]), 1); n != 0 {
		t.Fatalf("ack-only DrainEvents = %d, want 0", n)
	}
	if activePinCount() != 0 {
		t.Fatalf("ack-only DrainEvents did not release pin: active=%d", activePinCount())
	}
	if !isFDReadable(t, fd) {
		t.Fatal("ack-only DrainEvents cleared wake fd")
	}
}

func TestPinOwnedReturnAliasCloning(t *testing.T) {
	initEventsForTest(t)

	if pid, addr, length := PinOwnedReturn(nil); pid != 0 || addr != 0 || length != 0 {
		t.Fatalf("PinOwnedReturn(nil) = (%d, %#x, %d), want (0, 0, 0)", pid, addr, length)
	}

	// Non-overlapping heap slice is pinned zero-copy.
	heapBuf := makePattern(128)
	pid, addr, length := PinOwnedReturn(heapBuf)
	if pid == 0 || addr != uintptr(unsafe.Pointer(unsafe.SliceData(heapBuf))) || length != 128 {
		t.Fatalf("zero-copy PinOwnedReturn mismatch: pid=%d addr=%#x len=%d", pid, addr, length)
	}
	ReleasePin(pid)
	ReleasePin(pid) // idempotent

	// Adjacent slices do not overlap -> zero-copy.
	backing := makePattern(64)
	pidAdj, addrAdj, _ := PinOwnedReturn(backing[32:64], backing[0:32:32])
	if addrAdj != uintptr(unsafe.Pointer(&backing[32])) {
		t.Fatal("adjacent non-overlapping slice was unnecessarily cloned")
	}
	ReleasePin(pidAdj)

	// Overlapping C-allocated borrowed input must be cloned before pinning.
	cBuf := Alloc(64)
	if cBuf == nil {
		t.Fatal("Alloc(64) returned nil")
	}
	borrowed := DirectSlice(cBuf, 64)
	copy(borrowed, makePattern(64))
	wantSub := bytes.Clone(borrowed[8:40])
	pidAlias, addrAlias, lenAlias := PinOwnedReturn(borrowed[8:40], borrowed)
	if pidAlias == 0 || lenAlias != 32 {
		Free(cBuf)
		t.Fatalf("alias PinOwnedReturn mismatch: pid=%d len=%d", pidAlias, lenAlias)
	}
	if addrAlias == uintptr(unsafe.Pointer(&borrowed[8])) {
		Free(cBuf)
		t.Fatal("overlapping slice was not cloned before pinning")
	}
	// Poison and free borrowed native buffer; pinned clone must remain intact.
	clear(borrowed)
	Free(cBuf)
	if got := readPinnedBytes(addrAlias, lenAlias); !bytes.Equal(got, wantSub) {
		ReleasePin(pidAlias)
		t.Fatalf("aliased clone content corrupted after freeing borrowed buffer")
	}
	ReleasePin(pidAlias)
	if activePinCount() != 0 {
		t.Fatalf("activePinCount = %d, want 0", activePinCount())
	}
}

func TestWriteFrameOwnedAndSendGoDoneOwned(t *testing.T) {
	initEventsForTest(t)

	pid, addr, length := PinBytes(makePattern(32))
	frame := Alloc(int32(FrameSize))
	defer Free(frame)
	if st := WriteFrameOwned(frame, pid, addr, length); st != StatusOK {
		ReleasePin(pid)
		t.Fatalf("WriteFrameOwned status=%d, want %d", st, StatusOK)
	}
	hdr := unsafe.Slice((*byte)(frame), 24)
	if gotLen := int64(binary.NativeEndian.Uint64(hdr[0:8])); gotLen != int64(length) {
		t.Fatalf("frame owned len=%d, want %d", gotLen, length)
	}
	if gotAddr := uintptr(binary.NativeEndian.Uint64(hdr[8:16])); gotAddr != addr {
		t.Fatalf("frame owned addr=%#x, want %#x", gotAddr, addr)
	}
	if gotPin := int64(binary.NativeEndian.Uint64(hdr[16:24])); gotPin != pid {
		t.Fatalf("frame owned pinID=%d, want %d", gotPin, pid)
	}
	ReleasePin(pid)

	// SendGoDoneOwned emits FlagOwned (empty) and FlagGoPin|FlagOwned (non-empty).
	SendGoDoneOwned(100, nil)
	SendGoDoneOwned(101, []byte("owned-async"))
	buf := make([]byte, 4096)
	n := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), nil, 0)
	evs := parseEventBatch(t, buf[:n])
	if len(evs) != 2 {
		t.Fatalf("SendGoDoneOwned drained %d events, want 2", len(evs))
	}
	if evs[0].flags != FlagOwned || evs[0].pinID != 0 || evs[0].dataLen != 0 {
		t.Fatalf("empty SendGoDoneOwned mismatch: %+v", evs[0])
	}
	if evs[1].flags != (FlagGoPin|FlagOwned) || evs[1].pinID == 0 || string(readPinnedBytes(evs[1].dataAddr, evs[1].dataLen)) != "owned-async" {
		t.Fatalf("non-empty SendGoDoneOwned mismatch: %+v", evs[1])
	}
	ReleasePin(evs[1].pinID)
	if activePinCount() != 0 {
		t.Fatalf("activePinCount = %d, want 0", activePinCount())
	}
}

func TestEventsBurst10000(t *testing.T) {
	fd := initEventsForTest(t)
	const total = 10000
	bigPayload := makePattern(EventInlineMax + 64)

	for i := range total {
		switch i % 4 {
		case 0:
			SendGoDone(int64(i), StatusOK, int64(i*7), nil)
		case 1:
			SendGoDone(int64(i), StatusOK, 0, []byte{byte(i), byte(i >> 8), 0x5A})
		case 2:
			SendGoDone(int64(i), StatusOK, 0, bigPayload)
		default:
			CancelKotlin(int64(i))
		}
	}

	buf := make([]byte, 65536)
	var acks []int64
	seen := 0
	for {
		var ackPtr unsafe.Pointer
		if len(acks) > 0 {
			ackPtr = unsafe.Pointer(&acks[0])
		}
		n := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), ackPtr, int32(len(acks)))
		acks = acks[:0]
		if n == 0 {
			break
		}
		for _, ev := range parseEventBatch(t, buf[:n]) {
			if ev.id != int64(seen) {
				t.Fatalf("FIFO order broken at %d: got id=%d", seen, ev.id)
			}
			if ev.flags&FlagGoPin != 0 && ev.flags&FlagOwned == 0 {
				acks = append(acks, ev.pinID)
			}
			seen++
		}
	}
	if len(acks) > 0 {
		DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), unsafe.Pointer(&acks[0]), int32(len(acks)))
	}
	if seen != total {
		t.Fatalf("drained %d events, want %d", seen, total)
	}
	if isFDReadable(t, fd) {
		t.Fatal("wake fd still readable after draining 10,000 burst")
	}
	if got := activePinCount(); got != 0 {
		t.Fatalf("activePinCount after burst = %d, want 0", got)
	}
}

func startTestEventLoop(t *testing.T, dupFD int) <-chan struct{} {
	t.Helper()
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		buf := make([]byte, 65536)
		pfds := []unix.PollFd{{Fd: int32(dupFD), Events: unix.POLLIN}}
		var acks []int64
		for {
			if _, err := unix.Poll(pfds, -1); err != nil {
				if err == unix.EINTR {
					continue
				}
				return
			}
			for {
				var ackPtr unsafe.Pointer
				if len(acks) > 0 {
					ackPtr = unsafe.Pointer(&acks[0])
				}
				n := DrainEvents(unsafe.Pointer(&buf[0]), int32(len(buf)), ackPtr, int32(len(acks)))
				acks = acks[:0]
				if n < 0 {
					return
				}
				if n == 0 {
					break
				}
				for _, ev := range parseEventBatch(t, buf[:n]) {
					var payload []byte
					switch {
					case ev.flags&FlagInline != 0:
						payload = ev.inline
					case ev.flags&FlagGoPin != 0:
						payload = readPinnedBytes(ev.dataAddr, ev.dataLen)
						acks = append(acks, ev.pinID)
					}
					if ev.kind == EventInvokeKtSync || ev.kind == EventInvokeKtAsync {
						handleTestCallbackEvent(ev, payload)
					}
				}
			}
		}
	}()
	return loopDone
}

func TestEventfdPollSyncAsyncCallbacksAndReentrancy(t *testing.T) {
	fd := initEventsForTest(t)
	loopDone := startTestEventLoop(t, fd)

	// Sync scalar OK & error.
	if st, v, errMsg := InvokeKotlinSyncScalar(1, 10, 21, nil, 0); st != StatusOK || v != 42 || errMsg != "" {
		t.Fatalf("InvokeKotlinSyncScalar OK = (%d, %d, %q)", st, v, errMsg)
	}
	if st, _, errMsg := InvokeKotlinSyncScalar(2, 10, 0, nil, 0); st != StatusError || errMsg != "boom" {
		t.Fatalf("InvokeKotlinSyncScalar ERR = (%d, %q)", st, errMsg)
	}

	// Sync string & bytes with pooled AcquireWriter args.
	w, relW := AcquireWriter()
	w.WriteString("hello-sync")
	stS, gotS := InvokeKotlinSyncString(3, 10, 0, w.Ptr(), w.Len())
	relW()
	if stS != StatusOK || gotS != "echo:hello-sync" {
		t.Fatalf("InvokeKotlinSyncString = (%d, %q)", stS, gotS)
	}

	// Async callback with pooled AcquireWriter released immediately after enqueue.
	cbID, ch := RegisterCb()
	w2, relW2 := AcquireWriter()
	w2.WriteString("hello-async")
	err := InvokeKotlinAsync(cbID, 4, 10, 0, w2.Ptr(), w2.Len())
	relW2()
	if err != nil {
		t.Fatalf("InvokeKotlinAsync err=%v", err)
	}
	res := <-ch
	if res.Status != StatusOK || string(res.Data) != "async:hello-async" {
		t.Fatalf("InvokeKotlinAsync result = %+v", res)
	}

	// 5-level nested synchronous reentrancy without deadlock.
	if st, v, msg := InvokeKotlinSyncScalar(5, 10, 5, nil, 0); st != StatusOK || v != 16 || msg != "" {
		t.Fatalf("nested reentrancy = (%d, %d, %q), want (0, 16, \"\")", st, v, msg)
	}

	// Shutdown unblocks an in-flight sync callback AND exits WaitAndDrainEvents cleanly.
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		st, _, msg := InvokeKotlinSyncScalar(99, 10, 0, nil, 0) // method 99 never replies
		if st != StatusError || msg == "" {
			t.Errorf("shutdown pending sync cb = (%d, %q), want StatusError", st, msg)
		}
	}()
	time.Sleep(10 * time.Millisecond)
	ShutdownEvents()
	wg.Wait()
	select {
	case <-loopDone:
	case <-time.After(2 * time.Second):
		t.Fatal("eventfd poll loop did not exit after ShutdownEvents")
	}
}

func handleTestCallbackEvent(ev decodedEvent, payload []byte) {
	go func() {
		switch ev.aux {
		case 1: // double scalar
			CompleteKotlinCall(ev.id, StatusOK, ev.argB*2, nil, 0)
		case 2: // error string
			msg := []byte("boom")
			CompleteKotlinCall(ev.id, StatusError, 0, unsafe.Pointer(&msg[0]), int32(len(msg)))
		case 3: // echo string wire arg
			r := NewReader(payload)
			s, _ := r.ReadString()
			out := []byte("echo:" + s)
			CompleteKotlinCall(ev.id, StatusOK, 0, unsafe.Pointer(&out[0]), int32(len(out)))
		case 4: // async echo string wire arg
			r := NewReader(payload)
			s, _ := r.ReadString()
			out := []byte("async:" + s)
			CompleteKotlinCall(ev.id, StatusOK, 0, unsafe.Pointer(&out[0]), int32(len(out)))
		case 5: // 5-level nested sync reentrancy: f(0)=1, f(n)=f(n-1)+n => f(5)=1+1+2+3+4+5=16
			if ev.argB <= 0 {
				CompleteKotlinCall(ev.id, StatusOK, 1, nil, 0)
				return
			}
			st, sub, _ := InvokeKotlinSyncScalar(5, ev.argA, ev.argB-1, nil, 0)
			CompleteKotlinCall(ev.id, st, sub+ev.argB, nil, 0)
		}
	}()
}
