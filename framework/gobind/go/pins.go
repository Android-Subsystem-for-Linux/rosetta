package gobindrt

import (
	"bytes"
	"runtime"
	"sync"
	"sync/atomic"
	"unsafe"
)

type pinEntry struct {
	pinner runtime.Pinner
	// Keep the backing slice/string reachable until Unpin (also covers non-heap
	// pointers such as static string data where runtime.Pinner.Pin is a no-op).
	keepBytes []byte
	keepStr   string
}

var (
	nextPinID atomic.Int64
	pinMu     sync.Mutex
	pins      = map[int64]*pinEntry{}
)

// PinBytes pins a non-empty Go byte slice in memory until ReleasePin(pinID).
func PinBytes(data []byte) (pinID int64, addr uintptr, length int32) {
	if len(data) == 0 {
		return 0, 0, 0
	}
	length = checkedLen32(len(data))
	pinID, addr = registerPin(unsafe.Pointer(unsafe.SliceData(data)), data, "")
	return pinID, addr, length
}

// PinOwnedReturn pins data for a //gobind:owned return. If data overlaps any
// non-empty borrowed input slice, data is cloned first to prevent alias UAF
// when the caller releases the borrowed input buffer.
func PinOwnedReturn(data []byte, borrowed ...[]byte) (pinID int64, addr uintptr, length int32) {
	if len(data) == 0 {
		return 0, 0, 0
	}
	for _, b := range borrowed {
		if slicesOverlap(data, b) {
			data = bytes.Clone(data)
			break
		}
	}
	return PinBytes(data)
}

// ReleasePin unpins a previously pinned buffer. Calling with 0 or an already
// released pinID is a safe no-op.
func ReleasePin(pinID int64) {
	if pinID == 0 {
		return
	}
	pinMu.Lock()
	e := pins[pinID]
	delete(pins, pinID)
	pinMu.Unlock()
	if e != nil {
		e.pinner.Unpin()
	}
}

func registerPin(ptr unsafe.Pointer, keepBytes []byte, keepStr string) (int64, uintptr) {
	e := &pinEntry{keepBytes: keepBytes, keepStr: keepStr}
	e.pinner.Pin(ptr)
	id := nextPinID.Add(1)
	pinMu.Lock()
	pins[id] = e
	pinMu.Unlock()
	return id, uintptr(ptr)
}

func pinString(s string) (pinID int64, addr uintptr, length int32) {
	if len(s) == 0 {
		return 0, 0, 0
	}
	length = checkedLen32(len(s))
	pinID, addr = registerPin(unsafe.Pointer(unsafe.StringData(s)), nil, s)
	return pinID, addr, length
}

func releaseAckPins(ackPins unsafe.Pointer, ackCount int32) {
	if ackPins == nil || ackCount <= 0 {
		return
	}
	ids := unsafe.Slice((*int64)(ackPins), int(ackCount))
	var stackBuf [128]*pinEntry
	toUnpin := stackBuf[:0]
	pinMu.Lock()
	for _, id := range ids {
		if id == 0 {
			continue
		}
		if e := pins[id]; e != nil {
			delete(pins, id)
			toUnpin = append(toUnpin, e)
		}
	}
	pinMu.Unlock()
	for _, e := range toUnpin {
		e.pinner.Unpin()
	}
}

func slicesOverlap(data, borrowed []byte) bool {
	if len(data) == 0 || cap(borrowed) == 0 {
		return false
	}
	dStart := uintptr(unsafe.Pointer(unsafe.SliceData(data)))
	dEnd := dStart + uintptr(len(data))
	bStart := uintptr(unsafe.Pointer(unsafe.SliceData(borrowed)))
	bEnd := bStart + uintptr(cap(borrowed))
	return dStart < bEnd && bStart < dEnd
}
