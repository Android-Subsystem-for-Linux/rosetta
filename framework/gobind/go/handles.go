package gobindrt

import (
	"context"
	"sync"
	"sync/atomic"
	"unsafe"
)

// CbResult carries the completion payload of a Kotlin callback (sync or async).
type CbResult struct {
	Status int32
	Scalar int64
	Data   []byte
}

var (
	nextHandle atomic.Int64
	nextCbID   atomic.Int64

	handleMu sync.RWMutex
	handles  = map[int64]any{}

	cancelMu sync.Mutex
	cancels  = map[int64]context.CancelFunc{}

	cbMu sync.Mutex
	cbs  = map[int64]chan CbResult{}
)

// PutHandle inserts v into the handle table and returns its non-zero handle ID.
func PutHandle(v any) int64 {
	id := nextHandle.Add(1)
	handleMu.Lock()
	handles[id] = v
	handleMu.Unlock()
	return id
}

// GetHandle looks up a live Go object by handle ID without removing it.
func GetHandle(id int64) (any, bool) {
	if id == 0 {
		return nil, false
	}
	handleMu.RLock()
	v, ok := handles[id]
	handleMu.RUnlock()
	return v, ok
}

// TakeHandle atomically removes and returns the Go object registered under id.
func TakeHandle(id int64) (any, bool) {
	if id == 0 {
		return nil, false
	}
	handleMu.Lock()
	v, ok := handles[id]
	if ok {
		delete(handles, id)
	}
	handleMu.Unlock()
	return v, ok
}

// ReleaseHandle removes handle from the Go handle table.
func ReleaseHandle(handle int64) {
	handleMu.Lock()
	delete(handles, handle)
	handleMu.Unlock()
}

// CloneHandle allocates a new handle ID referencing the same object, or 0 if handle is closed.
func CloneHandle(handle int64) int64 {
	if handle == 0 {
		return 0
	}
	handleMu.Lock()
	v, ok := handles[handle]
	if !ok {
		handleMu.Unlock()
		return 0
	}
	id := nextHandle.Add(1)
	handles[id] = v
	handleMu.Unlock()
	return id
}

// RegisterCancel associates cancel with an in-flight asynchronous Go call.
func RegisterCancel(callID int64, cancel context.CancelFunc) {
	cancelMu.Lock()
	cancels[callID] = cancel
	cancelMu.Unlock()
}

// RemoveCancel removes the cancellation entry for a completed asynchronous Go call.
func RemoveCancel(callID int64) {
	cancelMu.Lock()
	delete(cancels, callID)
	cancelMu.Unlock()
}

// CancelGoCall invokes the cancellation function registered for callID, if still active.
func CancelGoCall(callID int64) {
	cancelMu.Lock()
	cancel := cancels[callID]
	cancelMu.Unlock()
	if cancel != nil {
		cancel()
	}
}

// RegisterCb allocates a callback ID and buffered result channel for a Kotlin callback.
func RegisterCb() (int64, chan CbResult) {
	cbID := nextCbID.Add(1)
	ch := make(chan CbResult, 1)
	cbMu.Lock()
	cbs[cbID] = ch
	cbMu.Unlock()
	return cbID, ch
}

// RemoveCb removes a Kotlin callback entry when invocation fails before dispatch.
func RemoveCb(cbID int64) {
	cbMu.Lock()
	delete(cbs, cbID)
	cbMu.Unlock()
}

// CompleteKotlinCall copies any payload synchronously and delivers the completion result.
func CompleteKotlinCall(cbID int64, status int32, scalar int64, dataPtr unsafe.Pointer, dataLen int32) {
	var copied []byte
	if dataLen > 0 && dataPtr != nil {
		copied = make([]byte, int(dataLen))
		copy(copied, unsafe.Slice((*byte)(dataPtr), int(dataLen)))
	}
	cbMu.Lock()
	ch := cbs[cbID]
	delete(cbs, cbID)
	cbMu.Unlock()
	if ch != nil {
		ch <- CbResult{Status: status, Scalar: scalar, Data: copied}
	}
}

func failAllPendingCbs() {
	cbMu.Lock()
	pending := cbs
	cbs = map[int64]chan CbResult{}
	cbMu.Unlock()
	if len(pending) == 0 {
		return
	}
	res := CbResult{Status: StatusError, Data: []byte(eventsShutdownMsg)}
	for _, ch := range pending {
		ch <- res
	}
}
