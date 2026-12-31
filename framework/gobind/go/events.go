package gobindrt

import (
	"bytes"
	"encoding/binary"
	"errors"
	"sync"
	"unsafe"
)

// Event wire protocol constants shared with Kotlin GoEventLoop.
//
// EventHeader layout (56 bytes, native endian, 8-byte aligned):
//
//	[0..3]   kind     u32 : 1=GO_DONE, 2=CANCEL_KT, 3=DROP_KT_HANDLE, 4=INVOKE_KT_SYNC, 5=INVOKE_KT_ASYNC
//	[4..7]   aux      i32 : GO_DONE->status; INVOKE_KT_*->methodId
//	[8..15]  id       i64 : callId / cbId / kotlinHandle (for DROP)
//	[16..23] argA     i64 : GO_DONE->scalar/handle; INVOKE_KT_*->kotlinHandle
//	[24..31] argB     i64 : INVOKE_KT_*->arg0; GO_DONE->0
//	[32..39] dataAddr i64 : FLAG_GO_PIN->raw pointer (0 otherwise)
//	[40..47] pinId    i64 : FLAG_GO_PIN->Go pinId (0 otherwise)
//	[48..51] dataLen  i32 : payload byte length (>=0)
//	[52..55] flags    u32 : bit0=INLINE(1), bit1=GO_PIN(2), bit2=OWNED(4)
const (
	EventHeaderSize = 56
	EventInlineMax  = FrameInlineCap // 4080

	EventGoDone        uint32 = 1
	EventCancelKt      uint32 = 2
	EventDropKtHandle  uint32 = 3
	EventInvokeKtSync  uint32 = 4
	EventInvokeKtAsync uint32 = 5

	FlagInline uint32 = 1 << 0
	FlagGoPin  uint32 = 1 << 1
	FlagOwned  uint32 = 1 << 2

	eventsUninitializedMsg = "gobind: event loop not initialized"
	eventsShutdownMsg      = "gobind: event loop shut down"
)

type eventItem struct {
	kind     uint32
	aux      int32
	id       int64
	argA     int64
	argB     int64
	bytes    []byte
	str      string
	dataAddr uintptr
	pinID    int64
	dataLen  int32
	owned    bool
}

func (e *eventItem) payloadLen() int {
	if len(e.bytes) > 0 {
		return len(e.bytes)
	}
	return len(e.str)
}

var (
	qMu       sync.Mutex
	qWake     *wakeFD
	qEvents   []eventItem
	qHead     int
	qNotified bool
	qShutdown bool
)

// InitEvents initializes the Go->Kotlin event queue (idempotently) and returns
// a CLOEXEC-duplicated eventfd owned by the caller, or -1 on failure.
func InitEvents() int32 {
	qMu.Lock()
	defer qMu.Unlock()
	if qWake == nil {
		w, err := newWakeFD()
		if err != nil {
			return -1
		}
		dupFD, err := w.dupReadFD()
		if err != nil {
			w.close()
			return -1
		}
		releaseQueuedOwnedPinsLocked()
		clear(qEvents)
		qEvents = nil
		qHead = 0
		qNotified = false
		qShutdown = false
		qWake = w
		return int32(dupFD)
	}
	dupFD, err := qWake.dupReadFD()
	if err != nil {
		return -1
	}
	return int32(dupFD)
}

// ShutdownEvents marks the event loop shut down, wakes the consumer's dupFd,
// closes Go's eventfd, and fails any pending synchronous callbacks.
func ShutdownEvents() {
	qMu.Lock()
	if qShutdown {
		qMu.Unlock()
		return
	}
	qShutdown = true
	w := qWake
	qWake = nil
	if w != nil {
		// Notify before closing Go's fd so Kotlin's dupFd wakes immediately.
		w.notify()
	}
	qMu.Unlock()
	if w != nil {
		w.close()
	}
	failAllPendingCbs()
}

// DrainEvents releases ackPins and drains queued events into buf without blocking.
// Passing buf == nil or capBytes < EventHeaderSize flushes ackPins only and returns 0
// without touching the event queue or wake fd.
// Returns the number of bytes written, 0 when empty, or -1 when shut down and empty.
func DrainEvents(buf unsafe.Pointer, capBytes int32, ackPins unsafe.Pointer, ackCount int32) int32 {
	releaseAckPins(ackPins, ackCount)
	if buf == nil || capBytes < EventHeaderSize {
		return 0
	}
	qMu.Lock()
	n := drainEventsLocked(buf, capBytes)
	qMu.Unlock()
	return n
}

// SendGoDone delivers the completion result of an async Go call back to Kotlin.
func SendGoDone(callID int64, status int32, scalar int64, data []byte) {
	var payload []byte
	if len(data) > 0 {
		// Copy <= FrameSize slices so pooled AcquireWriter buffers can be
		// returned immediately; larger slices are already on the Go heap and
		// are pinned zero-copy on drain.
		if len(data) <= FrameSize {
			payload = bytes.Clone(data)
		} else {
			payload = data
		}
	}
	enqueueEvent(eventItem{
		kind:  EventGoDone,
		aux:   status,
		id:    callID,
		argA:  scalar,
		bytes: payload,
	})
}

// SendGoDoneString delivers an async Go string result or error to Kotlin without copying s.
func SendGoDoneString(callID int64, status int32, s string) {
	enqueueEvent(eventItem{
		kind: EventGoDone,
		aux:  status,
		id:   callID,
		str:  s,
	})
}

// SendGoDoneOwned delivers an async //gobind:owned byte slice return to Kotlin.
func SendGoDoneOwned(callID int64, data []byte, borrowed ...[]byte) {
	if len(data) == 0 {
		enqueueEvent(eventItem{
			kind:  EventGoDone,
			aux:   StatusOK,
			id:    callID,
			owned: true,
		})
		return
	}
	pinID, addr, length := PinOwnedReturn(data, borrowed...)
	if errMsg := enqueueEvent(eventItem{
		kind:     EventGoDone,
		aux:      StatusOK,
		id:       callID,
		dataAddr: addr,
		pinID:    pinID,
		dataLen:  length,
		owned:    true,
	}); errMsg != "" {
		ReleasePin(pinID)
	}
}

// CancelKotlin requests cancellation of an in-flight async Kotlin callback.
func CancelKotlin(cbID int64) {
	enqueueEvent(eventItem{
		kind: EventCancelKt,
		id:   cbID,
	})
}

// DropKotlinHandle releases a Kotlin-side interface handle when its Go proxy is collected.
func DropKotlinHandle(handle int64) {
	if handle == 0 {
		return
	}
	enqueueEvent(eventItem{
		kind: EventDropKtHandle,
		id:   handle,
	})
}

// InvokeKotlinSyncScalar calls a synchronous Kotlin callback expecting a 64-bit scalar or void result.
func InvokeKotlinSyncScalar(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, int64, string) {
	res := invokeKotlinSync(methodID, handle, arg0, argsPtr, argsLen)
	if res.Status == StatusOK {
		return StatusOK, res.Scalar, ""
	}
	return res.Status, 0, string(res.Data)
}

// InvokeKotlinSyncBytes calls a synchronous Kotlin callback expecting a byte slice or wire record.
func InvokeKotlinSyncBytes(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, []byte) {
	res := invokeKotlinSync(methodID, handle, arg0, argsPtr, argsLen)
	return res.Status, res.Data
}

// InvokeKotlinSyncString calls a synchronous Kotlin callback expecting a UTF-8 string result.
func InvokeKotlinSyncString(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, string) {
	res := invokeKotlinSync(methodID, handle, arg0, argsPtr, argsLen)
	return res.Status, string(res.Data)
}

// InvokeKotlinAsync enqueues an asynchronous Kotlin callback and returns any dispatch error.
func InvokeKotlinAsync(
	cbID int64,
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) error {
	if errMsg := enqueueEvent(eventItem{
		kind:  EventInvokeKtAsync,
		aux:   methodID,
		id:    cbID,
		argA:  handle,
		argB:  arg0,
		bytes: snapshotArgs(argsPtr, argsLen),
	}); errMsg != "" {
		return errors.New(errMsg)
	}
	return nil
}

func invokeKotlinSync(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) CbResult {
	cbID, ch := RegisterCb()
	if errMsg := enqueueEvent(eventItem{
		kind:  EventInvokeKtSync,
		aux:   methodID,
		id:    cbID,
		argA:  handle,
		argB:  arg0,
		bytes: snapshotArgs(argsPtr, argsLen),
	}); errMsg != "" {
		RemoveCb(cbID)
		return CbResult{Status: StatusError, Data: []byte(errMsg)}
	}
	return <-ch
}

func enqueueEvent(ev eventItem) string {
	qMu.Lock()
	if qShutdown {
		qMu.Unlock()
		return eventsShutdownMsg
	}
	if qWake == nil {
		qMu.Unlock()
		return eventsUninitializedMsg
	}
	qEvents = append(qEvents, ev)
	if !qNotified {
		qNotified = true
		qWake.notify()
	}
	qMu.Unlock()
	return ""
}

func drainEventsLocked(buf unsafe.Pointer, capBytes int32) int32 {
	if qHead == len(qEvents) {
		if qShutdown {
			return -1
		}
		// Reset level-triggered wake fd under qMu so no concurrent enqueue can be missed.
		if qWake != nil {
			qWake.drainReset()
			qNotified = false
		}
		return 0
	}
	dst := unsafe.Slice((*byte)(buf), int(capBytes))
	off := 0
	for qHead < len(qEvents) {
		nextOff, ok := encodeEvent(dst, off, &qEvents[qHead])
		if !ok {
			break
		}
		qEvents[qHead] = eventItem{}
		qHead++
		off = nextOff
	}
	compactQueueLocked()
	// Reset wake fd under qMu iff the queue is now completely drained.
	if qHead == len(qEvents) && qWake != nil && !qShutdown {
		qWake.drainReset()
		qNotified = false
	}
	return int32(off)
}

func compactQueueLocked() {
	if qHead == len(qEvents) {
		if cap(qEvents) > 256 {
			qEvents = nil
		} else {
			qEvents = qEvents[:0]
		}
		qHead = 0
		return
	}
	if qHead >= 64 && qHead*2 >= len(qEvents) {
		rem := copy(qEvents, qEvents[qHead:])
		clear(qEvents[rem:])
		qEvents = qEvents[:rem]
		qHead = 0
	}
}

func encodeEvent(dst []byte, off int, ev *eventItem) (int, bool) {
	capBytes := len(dst)
	if off+EventHeaderSize > capBytes {
		return off, false
	}
	if ev.owned {
		flags := FlagOwned
		if ev.pinID != 0 {
			flags |= FlagGoPin
		}
		writeEventHeader(dst[off:], ev, ev.dataAddr, ev.pinID, ev.dataLen, flags)
		return off + EventHeaderSize, true
	}
	n := ev.payloadLen()
	if n == 0 {
		writeEventHeader(dst[off:], ev, 0, 0, 0, 0)
		return off + EventHeaderSize, true
	}
	if n <= EventInlineMax {
		need := EventHeaderSize + alignUp8(n)
		if off+need <= capBytes {
			writeEventHeader(dst[off:], ev, 0, 0, int32(n), FlagInline)
			if len(ev.bytes) > 0 {
				copy(dst[off+EventHeaderSize:], ev.bytes)
			} else {
				copy(dst[off+EventHeaderSize:], ev.str)
			}
			clear(dst[off+EventHeaderSize+n : off+need])
			return off + need, true
		}
		// Leave at head for the next batch so <= 4080B payloads inline instead of pinning.
		if off > 0 && need <= capBytes {
			return off, false
		}
	}
	var (
		pinID  int64
		addr   uintptr
		length int32
	)
	if len(ev.bytes) > 0 {
		pinID, addr, length = PinBytes(ev.bytes)
	} else {
		pinID, addr, length = pinString(ev.str)
	}
	writeEventHeader(dst[off:], ev, addr, pinID, length, FlagGoPin)
	return off + EventHeaderSize, true
}

func writeEventHeader(dst []byte, ev *eventItem, dataAddr uintptr, pinID int64, dataLen int32, flags uint32) {
	hdr := dst[:EventHeaderSize]
	binary.NativeEndian.PutUint32(hdr[0:4], ev.kind)
	binary.NativeEndian.PutUint32(hdr[4:8], uint32(ev.aux))
	binary.NativeEndian.PutUint64(hdr[8:16], uint64(ev.id))
	binary.NativeEndian.PutUint64(hdr[16:24], uint64(ev.argA))
	binary.NativeEndian.PutUint64(hdr[24:32], uint64(ev.argB))
	binary.NativeEndian.PutUint64(hdr[32:40], uint64(dataAddr))
	binary.NativeEndian.PutUint64(hdr[40:48], uint64(pinID))
	binary.NativeEndian.PutUint32(hdr[48:52], uint32(dataLen))
	binary.NativeEndian.PutUint32(hdr[52:56], flags)
}

func releaseQueuedOwnedPinsLocked() {
	for i := qHead; i < len(qEvents); i++ {
		if qEvents[i].pinID != 0 {
			ReleasePin(qEvents[i].pinID)
		}
	}
}

func snapshotArgs(ptr unsafe.Pointer, n int32) []byte {
	if ptr == nil || n <= 0 {
		return nil
	}
	out := make([]byte, int(n))
	copy(out, unsafe.Slice((*byte)(ptr), int(n)))
	return out
}

func alignUp8(n int) int {
	return (n + 7) &^ 7
}
