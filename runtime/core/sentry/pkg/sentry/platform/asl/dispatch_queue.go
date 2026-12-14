//go:build arm64

package asl

import (
	"math"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/asl/wire"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// dispatchQueue wraps the shared-memory wire.DispatchQueue producer side.
type dispatchQueue struct {
	raw *wire.DispatchQueue
}

func (q *dispatchQueue) init(raw *wire.DispatchQueue, fastPathDisabled bool) {
	q.raw = raw
	for i := range wire.MaxContextSlots {
		q.raw.Ring[i] = uint64(wire.InvalidContextID)
	}
	// Start near uint32 wrap-around so wrap bugs surface immediately.
	idx := ^uint32(0) - wire.MaxContextSlots*4
	atomic.StoreUint32(&q.raw.Head, idx)
	atomic.StoreUint32(&q.raw.Tail, idx)
	atomic.StoreUint32(&q.raw.SleepingThreads, 0)
	atomic.StoreUint32(&q.raw.WakeSeq, 0)
	if fastPathDisabled {
		atomic.StoreUint32(&q.raw.FastPathDisabled, 1)
	} else {
		atomic.StoreUint32(&q.raw.FastPathDisabled, 0)
	}
}

func (q *dispatchQueue) isEmpty() bool {
	return atomic.LoadUint32(&q.raw.Head) == atomic.LoadUint32(&q.raw.Tail)
}

// push enqueues cid into the lock-free ticket ring and wakes one sleeping
// executor thread if any are committed to sleep.
//
// Ordering: AddUint32(&Tail, 1) (LDADDAL) + StoreUint64(&Ring, v) (STLR)
// followed by LoadUint32(&SleepingThreads) (LDAR) forms an RCsc StoreLoad pair
// with the executor's fetch_add(&SleepingThreads, SeqCst) -> load(&Tail, SeqCst).
func (q *dispatchQueue) push(cid uint32) *platform.ContextError {
	next := atomic.AddUint32(&q.raw.Tail, 1)
	if next%wire.MaxContextSlots == atomic.LoadUint32(&q.raw.Head)%wire.MaxContextSlots {
		return corruptedSharedMemoryErr("dispatch queue is full")
	}
	idx := next - 1
	v := (uint64(idx) << wire.RingIndexShift) | uint64(cid)
	atomic.StoreUint64(&q.raw.Ring[idx%wire.MaxContextSlots], v)

	if atomic.LoadUint32(&q.raw.SleepingThreads) > 0 {
		atomic.AddUint32(&q.raw.WakeSeq, 1)
		futexWake(&q.raw.WakeSeq, 1)
	}
	return nil
}

func (q *dispatchQueue) wakeAll() {
	if q.raw == nil {
		return
	}
	atomic.AddUint32(&q.raw.WakeSeq, 1)
	futexWake(&q.raw.WakeSeq, math.MaxInt32)
}
