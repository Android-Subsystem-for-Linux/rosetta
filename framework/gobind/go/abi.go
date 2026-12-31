// Package gobindrt provides the cgo transport runtime shared by gobind-generated Go bridges.
package gobindrt

/*
#include "abi.h"
*/
import "C"

import (
	"encoding/binary"
	"fmt"
	"sync"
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

// framePool recycles noscan 4 KiB buffers for wire arguments and async payloads.
var framePool = sync.Pool{
	New: func() any {
		return new([FrameSize]byte)
	},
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

// DirectSlice views a //gobind:direct or //gobind:owned buffer as a non-nil Go byte slice without copying.
func DirectSlice(ptr unsafe.Pointer, n int32) []byte {
	if n <= 0 || ptr == nil {
		return []byte{}
	}
	return unsafe.Slice((*byte)(ptr), int(n))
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

// WriteFrameOwned writes a pinned //gobind:owned return descriptor into frame
// ([0..7]=length, [8..15]=addr, [16..23]=pinID) and returns StatusOK.
func WriteFrameOwned(frame unsafe.Pointer, pinID int64, addr uintptr, length int32) int32 {
	hdr := unsafe.Slice((*byte)(frame), 24)
	binary.NativeEndian.PutUint64(hdr[0:8], uint64(int64(length)))
	binary.NativeEndian.PutUint64(hdr[8:16], uint64(addr))
	binary.NativeEndian.PutUint64(hdr[16:24], uint64(pinID))
	return StatusOK
}

// WriteFrameBytes writes data inline when len(data) <= FrameInlineCap or via C.malloc otherwise.
func WriteFrameBytes(frame unsafe.Pointer, status int32, data []byte) int32 {
	return writeFrame(frame, status, data)
}

// WriteFrameString writes s into frame without allocating an intermediate []byte.
func WriteFrameString(frame unsafe.Pointer, status int32, s string) int32 {
	return writeFrame(frame, status, s)
}

func writeFrame[T ~[]byte | ~string](frame unsafe.Pointer, status int32, data T) int32 {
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
