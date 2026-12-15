//go:build arm64

package asl

import (
	"math"
	"runtime"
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
	// Start near uint32 wrap-around so wrap bugs surface immediately.
	idx := ^uint32(0) - wire.MaxContextSlots*4
	// Pre-arm every Vyukov ring slot with its first expected producer ticket so
	// producers never clobber a slot still being read by a slow consumer from the
	// previous lap.
	for offset := range wire.MaxContextSlots {
		ticket := idx + offset
		q.raw.Ring[ticket%wire.MaxContextSlots] = (uint64(ticket) << wire.RingIndexShift) | uint64(wire.InvalidContextID)
	}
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

// push enqueues cid into the lock-free Vyukov ticket ring and wakes one sleeping
// executor thread if any are committed to sleep.
//
// Ordering: AddUint32(&Tail, 1) (LDADDAL) + StoreUint64(&Ring, v) (STLR)
// followed by LoadUint32(&SleepingThreads) (LDAR) forms an RCsc StoreLoad pair
// with the executor's fetch_add(&SleepingThreads, SeqCst) -> load(&Tail, SeqCst).
func (q *dispatchQueue) push(cid uint32, dead *atomic.Bool, liveThreads, awakeContexts int32) *platform.ContextError {
	next := atomic.AddUint32(&q.raw.Tail, 1)
	head := atomic.LoadUint32(&q.raw.Head)
	// A consumer may already have claimed our ticket (head >= next, making
	// int32(next-head) <= 0); only >= MaxContextSlots indicates genuine overflow.
	if int32(next-head) >= int32(wire.MaxContextSlots) {
		return corruptedSharedMemoryErr("dispatch queue is full")
	}
	idx := next - 1
	slot := &q.raw.Ring[idx%wire.MaxContextSlots]
	expected := (uint64(idx) << wire.RingIndexShift) | uint64(wire.InvalidContextID)
	for cur := atomic.LoadUint64(slot); cur != expected; cur = atomic.LoadUint64(slot) {
		if dead != nil && dead.Load() {
			return errDeadSubprocessContext
		}
		seq := uint32(cur >> wire.RingIndexShift)
		if int32(seq-idx) > 0 || (seq == idx && uint32(cur) != wire.InvalidContextID) {
			return corruptedSharedMemoryErr("dispatch queue ring sequence corrupted")
		}
		runtime.Gosched()
	}
	v := (uint64(idx) << wire.RingIndexShift) | uint64(cid)
	atomic.StoreUint64(slot, v)

	if sleeping := atomic.LoadUint32(&q.raw.SleepingThreads); sleeping > 0 {
		// Wake a sleeping executor thread only when fewer executor threads are
		// currently awake than runnable guest contexts (or none are awake).
		// Any already-awake thread checks !is_empty_seqcst() before sleeping,
		// so skipping redundant futexWake avoids waking extra threads to contend
		// with Sentry on ping-pong workloads.
		active := liveThreads - int32(sleeping)
		if active <= 0 || active < awakeContexts {
			atomic.AddUint32(&q.raw.WakeSeq, 1)
			futexWake(&q.raw.WakeSeq, 1)
		}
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
