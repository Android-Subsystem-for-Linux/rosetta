//go:build arm64

package asl

import (
	"math"
	"runtime"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// dispatchQueue wraps the shared-memory hosted.DispatchQueue producer side.
type dispatchQueue struct {
	raw *hosted.DispatchQueue
}

func (q *dispatchQueue) init(raw *hosted.DispatchQueue, fastPathDisabled bool) {
	q.raw = raw
	// Start near uint32 wrap-around so wrap bugs surface immediately.
	idx := ^uint32(0) - hosted.MaxContextSlots*4
	// Pre-arm every Vyukov ring slot with its first expected producer ticket so
	// producers never clobber a slot still being read by a slow consumer from the
	// previous lap.
	for offset := range hosted.MaxContextSlots {
		ticket := idx + offset
		q.raw.Ring[ticket%hosted.MaxContextSlots] = (uint64(ticket) << hosted.RingIndexShift) | uint64(hosted.InvalidContextID)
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
// followed by LoadUint32(&SleepingThreads) (LDAR) and awakeContexts.Load()
// forms an RCsc StoreLoad pair with the executor's
// fetch_add(&SleepingThreads, SeqCst) -> load(&Tail, SeqCst) and concurrent
// contexts incrementing awakeContexts before pushing.
func (q *dispatchQueue) push(cid uint32, dead *atomic.Bool, liveThreads *atomic.Int32, awakeContexts *atomic.Uint32) *platform.ContextError {
	next := atomic.AddUint32(&q.raw.Tail, 1)
	head := atomic.LoadUint32(&q.raw.Head)
	// A consumer may already have claimed our ticket (head >= next, making
	// int32(next-head) <= 0); only >= MaxContextSlots indicates genuine overflow.
	if int32(next-head) >= int32(hosted.MaxContextSlots) {
		return corruptedSharedMemoryErr("dispatch queue is full")
	}
	idx := next - 1
	slot := &q.raw.Ring[idx%hosted.MaxContextSlots]
	expected := (uint64(idx) << hosted.RingIndexShift) | uint64(hosted.InvalidContextID)
	for cur := atomic.LoadUint64(slot); cur != expected; cur = atomic.LoadUint64(slot) {
		if dead != nil && dead.Load() {
			return errDeadSubprocessContext
		}
		seq := uint32(cur >> hosted.RingIndexShift)
		if int32(seq-idx) > 0 || (seq == idx && uint32(cur) != hosted.InvalidContextID) {
			return corruptedSharedMemoryErr("dispatch queue ring sequence corrupted")
		}
		runtime.Gosched()
	}
	v := (uint64(idx) << hosted.RingIndexShift) | uint64(cid)
	atomic.StoreUint64(slot, v)

	live := int32(1)
	if liveThreads != nil {
		live = liveThreads.Load()
	}
	if sleeping := atomic.LoadUint32(&q.raw.SleepingThreads); sleeping > 0 {
		// Load awakeContexts after publishing the slot and reading SleepingThreads
		// so a concurrent context waking up observes at least one pusher seeing both.
		awake := int32(1)
		if awakeContexts != nil {
			awake = max(1, int32(awakeContexts.Load()))
		}
		// Wake a sleeping executor thread only when fewer executor threads are
		// currently awake than runnable guest contexts (or none are awake).
		// Any already-awake thread checks !is_empty_seqcst() before sleeping,
		// so skipping redundant futexWake avoids waking extra threads to contend
		// with Sentry on ping-pong workloads.
		active := live - int32(sleeping)
		if active <= 0 || active < awake {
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
