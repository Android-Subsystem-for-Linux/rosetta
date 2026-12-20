package gobindrt

import (
	"bytes"
	"context"
	"encoding/binary"
	"math"
	"strings"
	"sync"
	"testing"
	"unsafe"
)

func TestWireNativeEndianRoundTrip(t *testing.T) {
	var w Writer
	w.WriteBool(true)
	w.WriteBool(false)
	w.WriteInt32(-0x1234567)
	w.WriteUint32(0xDEADBEEF)
	w.WriteInt64(-0x0123456789ABCDEF)
	w.WriteUint64(0xFEDCBA9876543210)
	w.WriteFloat32(3.25)
	w.WriteFloat64(-123.625)
	w.WriteString("hello\x00🚀日本語")
	w.WriteString("")
	w.WriteBytes([]byte{0x01, 0x00, 0xFE, 0xFF})
	w.WriteBytes(nil)

	raw := w.Bytes()
	// Verify native endianness directly on the encoded int32 at offset 2.
	if got := int32(binary.NativeEndian.Uint32(raw[2:6])); got != -0x1234567 {
		t.Fatalf("native-endian int32 mismatch: got %#x", got)
	}
	if got := binary.NativeEndian.Uint64(raw[18:26]); got != 0xFEDCBA9876543210 {
		t.Fatalf("native-endian uint64 mismatch: got %#x", got)
	}

	r := NewReader(raw)
	if b, err := r.ReadBool(); err != nil || !b {
		t.Fatalf("ReadBool(true): got (%v, %v)", b, err)
	}
	if b, err := r.ReadBool(); err != nil || b {
		t.Fatalf("ReadBool(false): got (%v, %v)", b, err)
	}
	if v, err := r.ReadInt32(); err != nil || v != -0x1234567 {
		t.Fatalf("ReadInt32: got (%d, %v)", v, err)
	}
	if v, err := r.ReadUint32(); err != nil || v != 0xDEADBEEF {
		t.Fatalf("ReadUint32: got (%#x, %v)", v, err)
	}
	if v, err := r.ReadInt64(); err != nil || v != -0x0123456789ABCDEF {
		t.Fatalf("ReadInt64: got (%#x, %v)", v, err)
	}
	if v, err := r.ReadUint64(); err != nil || v != 0xFEDCBA9876543210 {
		t.Fatalf("ReadUint64: got (%#x, %v)", v, err)
	}
	if v, err := r.ReadFloat32(); err != nil || v != 3.25 {
		t.Fatalf("ReadFloat32: got (%v, %v)", v, err)
	}
	if v, err := r.ReadFloat64(); err != nil || v != -123.625 {
		t.Fatalf("ReadFloat64: got (%v, %v)", v, err)
	}
	if s, err := r.ReadString(); err != nil || s != "hello\x00🚀日本語" {
		t.Fatalf("ReadString(utf8): got (%q, %v)", s, err)
	}
	if s, err := r.ReadString(); err != nil || s != "" {
		t.Fatalf("ReadString(empty): got (%q, %v)", s, err)
	}
	if b, err := r.ReadBytes(); err != nil || !bytes.Equal(b, []byte{0x01, 0x00, 0xFE, 0xFF}) {
		t.Fatalf("ReadBytes(non-empty): got (%x, %v)", b, err)
	}
	empty, err := r.ReadBytes()
	if err != nil || empty == nil || len(empty) != 0 {
		t.Fatalf("ReadBytes(empty): got (%#v, %v), want non-nil empty slice", empty, err)
	}
}

func TestReaderTruncatedAndNegativeLength(t *testing.T) {
	negLen := make([]byte, 4)
	binary.NativeEndian.PutUint32(negLen, uint32(math.MaxUint32)) // -1
	minInt32 := make([]byte, 4)
	binary.NativeEndian.PutUint32(minInt32, 0x80000000)
	overLen := make([]byte, 8)
	binary.NativeEndian.PutUint32(overLen[:4], 5)

	cases := []struct {
		name string
		buf  []byte
		read func(*Reader) error
	}{
		{"bool-empty", nil, func(r *Reader) error { _, err := r.ReadBool(); return err }},
		{"int32-short", make([]byte, 3), func(r *Reader) error { _, err := r.ReadInt32(); return err }},
		{"uint32-short", make([]byte, 3), func(r *Reader) error { _, err := r.ReadUint32(); return err }},
		{"float32-short", make([]byte, 3), func(r *Reader) error { _, err := r.ReadFloat32(); return err }},
		{"int64-short", make([]byte, 7), func(r *Reader) error { _, err := r.ReadInt64(); return err }},
		{"uint64-short", make([]byte, 7), func(r *Reader) error { _, err := r.ReadUint64(); return err }},
		{"float64-short", make([]byte, 7), func(r *Reader) error { _, err := r.ReadFloat64(); return err }},
		{"string-short-len", make([]byte, 2), func(r *Reader) error { _, err := r.ReadString(); return err }},
		{"string-neg-len", negLen, func(r *Reader) error { _, err := r.ReadString(); return err }},
		{"string-min-int32", minInt32, func(r *Reader) error { _, err := r.ReadString(); return err }},
		{"string-short-body", overLen, func(r *Reader) error { _, err := r.ReadString(); return err }},
		{"bytes-short-len", make([]byte, 2), func(r *Reader) error { _, err := r.ReadBytes(); return err }},
		{"bytes-neg-len", negLen, func(r *Reader) error { _, err := r.ReadBytes(); return err }},
		{"bytes-min-int32", minInt32, func(r *Reader) error { _, err := r.ReadBytes(); return err }},
		{"bytes-short-body", overLen, func(r *Reader) error { _, err := r.ReadBytes(); return err }},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			r := NewReader(tc.buf)
			if err := tc.read(&r); err == nil {
				t.Fatalf("%s: expected truncation error, got nil", tc.name)
			}
		})
	}
}

func TestFrameWriterInlineAndOverflowBoundaries(t *testing.T) {
	frame := Alloc(int32(FrameSize))
	if frame == nil {
		t.Fatal("Alloc(FrameSize) returned nil")
	}
	defer Free(frame)

	t.Run("empty", func(t *testing.T) {
		w := NewFrameWriter(frame)
		if st := w.FinishFrame(frame, StatusOK); st != StatusOK {
			t.Fatalf("status=%d, want %d", st, StatusOK)
		}
		n, heapPtr := readFrameHeader(frame)
		if n != 0 || heapPtr != nil {
			t.Fatalf("header=(%d, %v), want (0, nil)", n, heapPtr)
		}
	})

	t.Run("inline-4080B", func(t *testing.T) {
		payload := makePattern(FrameInlineCap - 4)
		w := NewFrameWriter(frame)
		w.WriteBytes(payload)
		if w.Len() != int32(FrameInlineCap) {
			t.Fatalf("Len()=%d, want %d", w.Len(), FrameInlineCap)
		}
		if st := w.FinishFrame(frame, StatusOK); st != StatusOK {
			t.Fatalf("status=%d, want %d", st, StatusOK)
		}
		n, heapPtr := readFrameHeader(frame)
		if n != int64(FrameInlineCap) || heapPtr != nil {
			t.Fatalf("header=(%d, %v), want (%d, nil)", n, heapPtr, FrameInlineCap)
		}
		inline := unsafe.Slice((*byte)(unsafe.Add(frame, FrameHeaderSize)), int(n))
		r := NewReader(inline)
		got, err := r.ReadBytes()
		if err != nil || !bytes.Equal(got, payload) {
			t.Fatalf("inline decode mismatch: err=%v, len=%d", err, len(got))
		}
	})

	t.Run("overflow-4081B", func(t *testing.T) {
		payload := makePattern(FrameInlineCap - 3) // 4B length + 4077B body = 4081B
		w := NewFrameWriter(frame)
		w.WriteBytes(payload)
		if w.Len() != int32(FrameInlineCap+1) {
			t.Fatalf("Len()=%d, want %d", w.Len(), FrameInlineCap+1)
		}
		if st := w.FinishFrame(frame, StatusOK); st != StatusOK {
			t.Fatalf("status=%d, want %d", st, StatusOK)
		}
		n, heapPtr := readFrameHeader(frame)
		if n != int64(FrameInlineCap+1) || heapPtr == nil {
			t.Fatalf("header=(%d, %v), want (%d, non-nil)", n, heapPtr, FrameInlineCap+1)
		}
		defer Free(heapPtr)
		r := NewReader(unsafe.Slice((*byte)(heapPtr), int(n)))
		got, err := r.ReadBytes()
		if err != nil || !bytes.Equal(got, payload) {
			t.Fatalf("overflow decode mismatch: err=%v, len=%d", err, len(got))
		}
	})
}

func TestWriteFramePrimitivesAndRecover(t *testing.T) {
	frame := Alloc(int32(FrameSize))
	if frame == nil {
		t.Fatal("Alloc(FrameSize) returned nil")
	}
	defer Free(frame)

	if st := WriteFrameScalar(frame, -9876543210); st != StatusOK {
		t.Fatalf("WriteFrameScalar status=%d", st)
	}
	if val, heapPtr := readFrameHeader(frame); val != -9876543210 || heapPtr != nil {
		t.Fatalf("scalar header=(%d, %v)", val, heapPtr)
	}

	// Inline string and overflow string.
	inlineStr := strings.Repeat("a", FrameInlineCap)
	if st := WriteFrameString(frame, StatusOK, inlineStr); st != StatusOK {
		t.Fatalf("WriteFrameString inline status=%d", st)
	}
	if n, heapPtr := readFrameHeader(frame); n != int64(FrameInlineCap) || heapPtr != nil {
		t.Fatalf("inline string header=(%d, %v)", n, heapPtr)
	}
	overflowStr := strings.Repeat("b", FrameInlineCap+1)
	if st := WriteFrameString(frame, StatusError, overflowStr); st != StatusError {
		t.Fatalf("WriteFrameString overflow status=%d", st)
	}
	n, heapPtr := readFrameHeader(frame)
	if n != int64(FrameInlineCap+1) || heapPtr == nil {
		t.Fatalf("overflow string header=(%d, %v)", n, heapPtr)
	}
	if got := string(unsafe.Slice((*byte)(heapPtr), int(n))); got != overflowStr {
		Free(heapPtr)
		t.Fatalf("overflow string content mismatch (len=%d)", len(got))
	}
	Free(heapPtr)

	// RecoverFrame turns panic into StatusError with message in frame.
	runPanic := func() (st int32) {
		defer RecoverFrame(frame, &st)
		panic("boom")
	}
	if st := runPanic(); st != StatusError {
		t.Fatalf("RecoverFrame status=%d, want %d", st, StatusError)
	}
	n, heapPtr = readFrameHeader(frame)
	if heapPtr != nil {
		defer Free(heapPtr)
	}
	gotMsg := string(unsafe.Slice((*byte)(unsafe.Add(frame, FrameHeaderSize)), int(n)))
	if gotMsg != "go panic: boom" {
		t.Fatalf("RecoverFrame msg=%q, want %q", gotMsg, "go panic: boom")
	}
}

func TestAllocErrBlockPreservesNulAndRecoverAsyncStart(t *testing.T) {
	for _, msg := range []string{"", "broken\x00pipe\x00🚀tail"} {
		ptr := AllocErrBlock(msg)
		if ptr == nil {
			t.Fatalf("AllocErrBlock(%q) returned nil", msg)
		}
		hdr := unsafe.Slice((*byte)(ptr), 4)
		gotLen := int(binary.NativeEndian.Uint32(hdr))
		if gotLen != len(msg) {
			Free(ptr)
			t.Fatalf("AllocErrBlock(%q) len=%d, want %d", msg, gotLen, len(msg))
		}
		body := string(unsafe.Slice((*byte)(unsafe.Add(ptr, 4)), gotLen))
		Free(ptr)
		if body != msg {
			t.Fatalf("AllocErrBlock body=%q, want %q", body, msg)
		}
	}

	runAsyncPanic := func() (errPtr unsafe.Pointer) {
		defer RecoverAsyncStart(&errPtr)
		panic("async\x00boom")
	}
	errPtr := runAsyncPanic()
	if errPtr == nil {
		t.Fatal("RecoverAsyncStart returned nil on panic")
	}
	defer Free(errPtr)
	n := int(binary.NativeEndian.Uint32(unsafe.Slice((*byte)(errPtr), 4)))
	got := string(unsafe.Slice((*byte)(unsafe.Add(errPtr, 4)), n))
	if got != "go panic: async\x00boom" {
		t.Fatalf("RecoverAsyncStart msg=%q", got)
	}
}

func TestSliceAndAllocHelpers(t *testing.T) {
	if Alloc(0) != nil || Alloc(-8) != nil {
		t.Fatal("Alloc(<=0) must return nil")
	}
	Free(nil)

	p := Alloc(4)
	if p == nil {
		t.Fatal("Alloc(4) returned nil")
	}
	defer Free(p)
	copy(unsafe.Slice((*byte)(p), 4), []byte{1, 2, 3, 4})

	if SliceFromC(nil, 4) != nil || SliceFromC(p, 0) != nil || SliceFromC(p, -1) != nil {
		t.Fatal("SliceFromC empty/nil must return nil")
	}
	if !bytes.Equal(SliceFromC(p, 4), []byte{1, 2, 3, 4}) {
		t.Fatal("SliceFromC content mismatch")
	}

	if s := DirectSlice(nil, 4); s == nil || len(s) != 0 {
		t.Fatalf("DirectSlice(nil, 4)=%#v, want non-nil empty", s)
	}
	if s := DirectSlice(p, 0); s == nil || len(s) != 0 {
		t.Fatalf("DirectSlice(p, 0)=%#v, want non-nil empty", s)
	}

	copied := CopyBytesFromC(p, 4)
	if !bytes.Equal(copied, []byte{1, 2, 3, 4}) {
		t.Fatalf("CopyBytesFromC=%x", copied)
	}
	unsafe.Slice((*byte)(p), 4)[0] = 99
	if copied[0] != 1 {
		t.Fatal("CopyBytesFromC aliased C memory")
	}
	if empty := CopyBytesFromC(nil, 4); empty == nil || len(empty) != 0 {
		t.Fatalf("CopyBytesFromC(nil, 4)=%#v, want non-nil empty", empty)
	}
	if empty := NonNilBytes(nil); empty == nil || len(empty) != 0 {
		t.Fatalf("NonNilBytes(nil)=%#v, want non-nil empty", empty)
	}
}

func TestAcquireWriterPoolReuseAndOverflow(t *testing.T) {
	w, release := AcquireWriter()
	if w.Ptr() != nil || w.Len() != 0 {
		release()
		t.Fatalf("empty writer Ptr=%v Len=%d", w.Ptr(), w.Len())
	}
	w.WriteInt64(0x1122334455667788)
	w.WriteUint64(0xAABBCCDDEEFF0011)
	if w.Ptr() == nil || w.Len() != 16 {
		release()
		t.Fatalf("writer Ptr=%v Len=%d, want non-nil/16", w.Ptr(), w.Len())
	}
	release()

	// Next pooled frame must have its 16-byte header cleared by releaseFrame.
	f := acquireFrame()
	for i := range FrameHeaderSize {
		if f[i] != 0 {
			releaseFrame(f)
			t.Fatalf("pooled frame header byte %d not cleared: %#x", i, f[i])
		}
	}
	releaseFrame(f)

	// Overflow past 4096B seamlessly grows onto the Go heap.
	big := makePattern(FrameSize + 1024)
	w2, release2 := AcquireWriter()
	w2.WriteBytes(big)
	if w2.Len() != int32(4+len(big)) || w2.Ptr() == nil {
		release2()
		t.Fatalf("overflow writer Len=%d Ptr=%v", w2.Len(), w2.Ptr())
	}
	r := NewReader(w2.Bytes())
	got, err := r.ReadBytes()
	release2()
	if err != nil || !bytes.Equal(got, big) {
		t.Fatalf("overflow AcquireWriter decode mismatch: err=%v len=%d", err, len(got))
	}
}

func TestHandlesConcurrentLifecycle(t *testing.T) {
	if _, ok := GetHandle(0); ok {
		t.Fatal("GetHandle(0) must be false")
	}
	if _, ok := TakeHandle(0); ok {
		t.Fatal("TakeHandle(0) must be false")
	}
	if CloneHandle(0) != 0 {
		t.Fatal("CloneHandle(0) must return 0")
	}

	const workers = 16
	const iters = 100
	var wg sync.WaitGroup
	wg.Add(workers)
	for worker := range workers {
		go func() {
			defer wg.Done()
			for i := range iters {
				val := worker*1000 + i
				h := PutHandle(val)
				if h == 0 {
					t.Errorf("PutHandle returned 0")
					return
				}
				if got, ok := GetHandle(h); !ok || got != val {
					t.Errorf("GetHandle(%d)=(%v, %v), want %d", h, got, ok, val)
					return
				}
				cloned := CloneHandle(h)
				if cloned == 0 || cloned == h {
					t.Errorf("CloneHandle(%d)=%d", h, cloned)
					return
				}
				if got, ok := TakeHandle(h); !ok || got != val {
					t.Errorf("TakeHandle(%d)=(%v, %v), want %d", h, got, ok, val)
					return
				}
				if _, ok := TakeHandle(h); ok {
					t.Errorf("second TakeHandle(%d) succeeded", h)
					return
				}
				if got, ok := GetHandle(cloned); !ok || got != val {
					t.Errorf("cloned GetHandle(%d)=(%v, %v), want %d", cloned, got, ok, val)
					return
				}
				ReleaseHandle(cloned)
				if CloneHandle(cloned) != 0 {
					t.Errorf("CloneHandle after ReleaseHandle(%d) succeeded", cloned)
					return
				}
			}
		}()
	}
	wg.Wait()
}

func TestCancelAndCallbackTables(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	RegisterCancel(42, cancel)
	CancelGoCall(42)
	if ctx.Err() == nil {
		t.Fatal("CancelGoCall did not cancel context")
	}
	RemoveCancel(42)
	CancelGoCall(42) // no-op after removal

	// CompleteKotlinCall copies native payload synchronously and passes scalar.
	cbID, ch := RegisterCb()
	buf := Alloc(5)
	if buf == nil {
		t.Fatal("Alloc(5) returned nil")
	}
	copy(unsafe.Slice((*byte)(buf), 5), "hello")
	CompleteKotlinCall(cbID, StatusOK, 777, buf, 5)
	copy(unsafe.Slice((*byte)(buf), 5), "XXXXX")
	Free(buf)

	res := <-ch
	if res.Status != StatusOK || res.Scalar != 777 || string(res.Data) != "hello" {
		t.Fatalf("CompleteKotlinCall result=%+v", res)
	}

	// RemoveCb makes late CompleteKotlinCall a no-op.
	cbID2, _ := RegisterCb()
	RemoveCb(cbID2)
	CompleteKotlinCall(cbID2, StatusError, 0, nil, 0)
}

func TestTakeFrameAndUninitializedCallbacks(t *testing.T) {
	frame := acquireFrame()
	defer releaseFrame(frame)

	WriteFrameString(unsafe.Pointer(frame), StatusOK, "inline-ok")
	if got := takeFrameString(frame); got != "inline-ok" {
		t.Fatalf("takeFrameString(inline)=%q", got)
	}

	big := strings.Repeat("z", FrameInlineCap+16)
	WriteFrameString(unsafe.Pointer(frame), StatusOK, big)
	if got := takeFrameString(frame); got != big {
		t.Fatalf("takeFrameString(overflow) len=%d, want %d", len(got), len(big))
	}

	raw := makePattern(FrameInlineCap + 32)
	WriteFrameBytes(unsafe.Pointer(frame), StatusOK, raw)
	if got := takeFrameBytes(frame); !bytes.Equal(got, raw) {
		t.Fatalf("takeFrameBytes(overflow) len=%d, want %d", len(got), len(raw))
	}

	InitCallbacks(nil, nil, nil, nil, nil)
	SendGoDone(1, StatusOK, 0, nil)
	SendGoDoneString(1, StatusOK, "noop")
	CancelKotlin(1)
	DropKotlinHandle(1)
	if st, _, msg := InvokeKotlinSyncScalar(1, 1, 0, nil, 0); st != StatusError || msg == "" {
		t.Fatalf("uninitialized scalar: (%d, %q)", st, msg)
	}
	if st, data := InvokeKotlinSyncBytes(1, 1, 0, nil, 0); st != StatusError || len(data) == 0 {
		t.Fatalf("uninitialized bytes: (%d, %q)", st, data)
	}
	if st, s := InvokeKotlinSyncString(1, 1, 0, nil, 0); st != StatusError || s == "" {
		t.Fatalf("uninitialized string: (%d, %q)", st, s)
	}
	if err := InvokeKotlinAsync(1, 1, 1, 0, nil, 0); err == nil {
		t.Fatal("uninitialized async expected error")
	}
}

func makePattern(n int) []byte {
	out := make([]byte, n)
	for i := range n {
		out[i] = byte((i*31 + 7) & 0xFF)
	}
	return out
}
