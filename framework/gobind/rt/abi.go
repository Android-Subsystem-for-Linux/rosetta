// Package gobindrt provides the cgo transport runtime shared by gobind-generated Go bridges.
package gobindrt

/*
#include "abi.h"
*/
import "C"

import (
	"encoding/binary"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"unsafe"
)

// Call status codes and 4 KiB call-frame layout constants shared with Kotlin GoCallFrame.
const (
	StatusOK        int32 = 0
	StatusError     int32 = 1
	StatusCanceled  int32 = 2
	FrameSize       int   = 4096
	FrameHeaderSize int   = 16
	FrameInlineCap  int   = FrameSize - FrameHeaderSize // 4080
)

var (
	goDoneFn        atomic.Uintptr
	cancelKtFn      atomic.Uintptr
	dropKtFn        atomic.Uintptr
	invokeKtSyncFn  atomic.Uintptr
	invokeKtAsyncFn atomic.Uintptr

	// framePool recycles noscan 4 KiB buffers for Go->Kotlin call frames and wire arguments.
	framePool = sync.Pool{
		New: func() any {
			return new([FrameSize]byte)
		},
	}
)

// InitCallbacks registers the JNA callback function pointers invoked from Go.
func InitCallbacks(doneFn, cancelFn, dropFn, syncFn, asyncFn unsafe.Pointer) {
	goDoneFn.Store(uintptr(doneFn))
	cancelKtFn.Store(uintptr(cancelFn))
	dropKtFn.Store(uintptr(dropFn))
	invokeKtSyncFn.Store(uintptr(syncFn))
	invokeKtAsyncFn.Store(uintptr(asyncFn))
}

// Free releases memory allocated via C.malloc (Alloc, WriteFrame*, AllocErrBlock).
func Free(ptr unsafe.Pointer) {
	if ptr != nil {
		C.free(ptr)
	}
}

// Alloc allocates size bytes via C.malloc, returning nil when size <= 0.
func Alloc(size int32) unsafe.Pointer {
	if size <= 0 {
		return nil
	}
	return C.malloc(C.size_t(size))
}

// SliceFromC views a C buffer as a Go byte slice without copying.
func SliceFromC(ptr unsafe.Pointer, n int32) []byte {
	if n <= 0 || ptr == nil {
		return nil
	}
	return unsafe.Slice((*byte)(ptr), int(n))
}

// DirectSlice views a //gobind:direct buffer as a non-nil Go byte slice without copying.
func DirectSlice(ptr unsafe.Pointer, n int32) []byte {
	if n <= 0 || ptr == nil {
		return []byte{}
	}
	return unsafe.Slice((*byte)(ptr), int(n))
}

// CopyBytesFromC copies a C buffer into a newly allocated non-nil Go byte slice.
func CopyBytesFromC(ptr unsafe.Pointer, n int32) []byte {
	if n <= 0 || ptr == nil {
		return []byte{}
	}
	out := make([]byte, int(n))
	copy(out, unsafe.Slice((*byte)(ptr), int(n)))
	return out
}

// NonNilBytes normalizes a nil or empty byte slice to a non-nil empty slice.
func NonNilBytes(b []byte) []byte {
	if len(b) == 0 {
		return []byte{}
	}
	return b
}

// WriteFrameScalar writes a 64-bit scalar result into frame and returns StatusOK.
func WriteFrameScalar(frame unsafe.Pointer, val int64) int32 {
	writeFrameHeader(frame, val, nil)
	return StatusOK
}

// WriteFrameBytes writes data inline when len(data) <= FrameInlineCap or via C.malloc otherwise.
func WriteFrameBytes(frame unsafe.Pointer, status int32, data []byte) int32 {
	n := len(data)
	if n == 0 {
		writeFrameHeader(frame, 0, nil)
		return status
	}
	if n <= FrameInlineCap {
		copy(unsafe.Slice((*byte)(unsafe.Add(frame, FrameHeaderSize)), n), data)
		writeFrameHeader(frame, int64(n), nil)
		return status
	}
	cPtr := mallocOrPanic(n)
	copy(unsafe.Slice((*byte)(cPtr), n), data)
	writeFrameHeader(frame, int64(n), cPtr)
	return status
}

// WriteFrameString writes s into frame without allocating an intermediate []byte.
func WriteFrameString(frame unsafe.Pointer, status int32, s string) int32 {
	n := len(s)
	if n == 0 {
		writeFrameHeader(frame, 0, nil)
		return status
	}
	if n <= FrameInlineCap {
		copy(unsafe.Slice((*byte)(unsafe.Add(frame, FrameHeaderSize)), n), s)
		writeFrameHeader(frame, int64(n), nil)
		return status
	}
	cPtr := mallocOrPanic(n)
	copy(unsafe.Slice((*byte)(cPtr), n), s)
	writeFrameHeader(frame, int64(n), cPtr)
	return status
}

// WriteFrameErr writes an error message into frame and returns status.
func WriteFrameErr(frame unsafe.Pointer, status int32, msg string) int32 {
	return WriteFrameString(frame, status, msg)
}

// RecoverFrame converts a panic inside a sync cgo entrypoint into a frame error.
// Must be invoked directly via defer.
func RecoverFrame(frame unsafe.Pointer, statusOut *int32) {
	if r := recover(); r != nil {
		*statusOut = WriteFrameErr(frame, StatusError, fmt.Sprintf("go panic: %v", r))
	}
}

// AllocErrBlock allocates a C-heap length-prefixed UTF-8 error block
// ([int32 native-endian len][len bytes]) that preserves embedded NUL bytes.
func AllocErrBlock(msg string) unsafe.Pointer {
	n := len(msg)
	ptr := mallocOrPanic(4 + n)
	dst := unsafe.Slice((*byte)(ptr), 4+n)
	binary.NativeEndian.PutUint32(dst[:4], uint32(n))
	copy(dst[4:], msg)
	return ptr
}

// RecoverAsyncStart converts a panic during async entrypoint setup into an error block.
// Must be invoked directly via defer.
func RecoverAsyncStart(errPtrOut *unsafe.Pointer) {
	if r := recover(); r != nil {
		*errPtrOut = AllocErrBlock(fmt.Sprintf("go panic: %v", r))
	}
}

// SendGoDone delivers the completion result of an async Go call back to Kotlin.
func SendGoDone(callID int64, status int32, scalar int64, data []byte) {
	fn := goDoneFn.Load()
	if fn == 0 {
		return
	}
	var ptr unsafe.Pointer
	if len(data) > 0 {
		ptr = unsafe.Pointer(unsafe.SliceData(data))
	}
	C.gobind_call_go_done(
		C.uintptr_t(fn),
		C.int64_t(callID),
		C.int32_t(status),
		C.int64_t(scalar),
		ptr,
		C.int32_t(len(data)),
	)
}

// SendGoDoneString delivers an async Go string result or error to Kotlin without copying s.
func SendGoDoneString(callID int64, status int32, s string) {
	fn := goDoneFn.Load()
	if fn == 0 {
		return
	}
	var ptr unsafe.Pointer
	if len(s) > 0 {
		ptr = unsafe.Pointer(unsafe.StringData(s))
	}
	C.gobind_call_go_done(
		C.uintptr_t(fn),
		C.int64_t(callID),
		C.int32_t(status),
		0,
		ptr,
		C.int32_t(len(s)),
	)
}

// CancelKotlin requests cancellation of an in-flight async Kotlin callback.
func CancelKotlin(cbID int64) {
	fn := cancelKtFn.Load()
	if fn == 0 {
		return
	}
	C.gobind_call_cancel_kt(C.uintptr_t(fn), C.int64_t(cbID))
}

// DropKotlinHandle releases a Kotlin-side interface handle when its Go proxy is collected.
func DropKotlinHandle(handle int64) {
	if handle == 0 {
		return
	}
	fn := dropKtFn.Load()
	if fn == 0 {
		return
	}
	C.gobind_call_drop_kt(C.uintptr_t(fn), C.int64_t(handle))
}

// InvokeKotlinSyncScalar calls a synchronous Kotlin callback expecting a 64-bit scalar or void result.
func InvokeKotlinSyncScalar(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, int64, string) {
	fn := invokeKtSyncFn.Load()
	if fn == 0 {
		return StatusError, 0, "gobind: callbacks not initialized"
	}
	frame := acquireFrame()
	defer releaseFrame(frame)
	rc := int32(C.gobind_call_invoke_kt_sync(
		C.uintptr_t(fn),
		C.int32_t(methodID),
		C.int64_t(handle),
		C.int64_t(arg0),
		argsPtr,
		C.int32_t(argsLen),
		unsafe.Pointer(&frame[0]),
	))
	if rc == StatusOK {
		return StatusOK, int64(binary.NativeEndian.Uint64(frame[:8])), ""
	}
	return rc, 0, takeFrameString(frame)
}

// InvokeKotlinSyncBytes calls a synchronous Kotlin callback expecting a byte slice or wire record.
func InvokeKotlinSyncBytes(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, []byte) {
	fn := invokeKtSyncFn.Load()
	if fn == 0 {
		return StatusError, []byte("gobind: callbacks not initialized")
	}
	frame := acquireFrame()
	defer releaseFrame(frame)
	rc := int32(C.gobind_call_invoke_kt_sync(
		C.uintptr_t(fn),
		C.int32_t(methodID),
		C.int64_t(handle),
		C.int64_t(arg0),
		argsPtr,
		C.int32_t(argsLen),
		unsafe.Pointer(&frame[0]),
	))
	return rc, takeFrameBytes(frame)
}

// InvokeKotlinSyncString calls a synchronous Kotlin callback expecting a UTF-8 string result.
func InvokeKotlinSyncString(
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) (int32, string) {
	fn := invokeKtSyncFn.Load()
	if fn == 0 {
		return StatusError, "gobind: callbacks not initialized"
	}
	frame := acquireFrame()
	defer releaseFrame(frame)
	rc := int32(C.gobind_call_invoke_kt_sync(
		C.uintptr_t(fn),
		C.int32_t(methodID),
		C.int64_t(handle),
		C.int64_t(arg0),
		argsPtr,
		C.int32_t(argsLen),
		unsafe.Pointer(&frame[0]),
	))
	return rc, takeFrameString(frame)
}

// InvokeKotlinAsync launches an asynchronous Kotlin callback and returns any synchronous startup error.
func InvokeKotlinAsync(
	cbID int64,
	methodID int32,
	handle int64,
	arg0 int64,
	argsPtr unsafe.Pointer,
	argsLen int32,
) error {
	fn := invokeKtAsyncFn.Load()
	if fn == 0 {
		return errors.New("gobind: callbacks not initialized")
	}
	frame := acquireFrame()
	defer releaseFrame(frame)
	rc := int32(C.gobind_call_invoke_kt_async(
		C.uintptr_t(fn),
		C.int64_t(cbID),
		C.int32_t(methodID),
		C.int64_t(handle),
		C.int64_t(arg0),
		argsPtr,
		C.int32_t(argsLen),
		unsafe.Pointer(&frame[0]),
	))
	if rc == StatusOK {
		return nil
	}
	if msg := takeFrameString(frame); msg != "" {
		return errors.New(msg)
	}
	return fmt.Errorf("gobind: async kotlin callback %d failed with status %d", methodID, rc)
}

func acquireFrame() *[FrameSize]byte {
	return framePool.Get().(*[FrameSize]byte)
}

func releaseFrame(frame *[FrameSize]byte) {
	clear(frame[:FrameHeaderSize])
	framePool.Put(frame)
}

func mallocOrPanic(n int) unsafe.Pointer {
	ptr := C.malloc(C.size_t(n))
	if ptr == nil {
		panic(fmt.Sprintf("gobind: C.malloc(%d) returned nil", n))
	}
	return ptr
}

func writeFrameHeader(frame unsafe.Pointer, valOrLen int64, heapPtr unsafe.Pointer) {
	hdr := unsafe.Slice((*byte)(frame), FrameHeaderSize)
	binary.NativeEndian.PutUint64(hdr[:8], uint64(valOrLen))
	*(*unsafe.Pointer)(unsafe.Add(frame, 8)) = heapPtr
}

func readFrameHeader(frame unsafe.Pointer) (int64, unsafe.Pointer) {
	hdr := unsafe.Slice((*byte)(frame), FrameHeaderSize)
	valOrLen := int64(binary.NativeEndian.Uint64(hdr[:8]))
	heapPtr := *(*unsafe.Pointer)(unsafe.Add(frame, 8))
	return valOrLen, heapPtr
}

func takeFrameBytes(frame *[FrameSize]byte) []byte {
	n, heapPtr := readFrameHeader(unsafe.Pointer(frame))
	if heapPtr != nil {
		var out []byte
		if n > 0 {
			out = make([]byte, int(n))
			copy(out, unsafe.Slice((*byte)(heapPtr), int(n)))
		}
		C.free(heapPtr)
		return out
	}
	if n <= 0 {
		return nil
	}
	out := make([]byte, int(n))
	copy(out, frame[FrameHeaderSize:FrameHeaderSize+int(n)])
	return out
}

func takeFrameString(frame *[FrameSize]byte) string {
	n, heapPtr := readFrameHeader(unsafe.Pointer(frame))
	if heapPtr != nil {
		var s string
		if n > 0 {
			s = string(unsafe.Slice((*byte)(heapPtr), int(n)))
		}
		C.free(heapPtr)
		return s
	}
	if n <= 0 {
		return ""
	}
	return string(frame[FrameHeaderSize : FrameHeaderSize+int(n)])
}
