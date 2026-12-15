//go:build arm64

package asl

import (
	"math/bits"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/asl/wire"
)

const maxFastWaiters = 64

// fastWaiter lets a Task goroutine share an active spinner's userspace polling
// loop when spinBudget is saturated, avoiding kernel FUTEX_WAIT/FUTEX_WAKE on
// multi-threaded and oversubscribed workloads while keeping the 1T fast path
// completely lock-free (waiterMask == 0).
type fastWaiter struct {
	as       *AddressSpace
	slot     *wire.ContextSlot
	cmd      uint32
	ch       chan struct{}
	timedOut atomic.Bool
}

type fastWaiterSet struct {
	mask  atomic.Uint64
	mu    sync.Mutex
	slots [maxFastWaiters]*fastWaiter
}

func (s *fastWaiterSet) hasWaiters() bool {
	return s.mask.Load() != 0
}

func (s *fastWaiterSet) add(w *fastWaiter) int {
	w.timedOut.Store(false)
	s.mu.Lock()
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == ^uint64(0) {
		return -1
	}
	idx := bits.TrailingZeros64(^m)
	s.slots[idx] = w
	s.mask.Store(m | (uint64(1) << idx))
	return idx
}

func (s *fastWaiterSet) removeIfPresent(idx int, w *fastWaiter) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.slots[idx] != w {
		return false
	}
	s.slots[idx] = nil
	s.mask.Store(s.mask.Load() &^ (uint64(1) << idx))
	return true
}

// poll checks all registered waiters without blocking if another spinner
// already holds the lock, waking any whose Doorbell has completed or whose
// AddressSpace has died. Returns true if at least one waiter made progress.
func (s *fastWaiterSet) poll() bool {
	if s.mask.Load() == 0 {
		return false
	}
	if !s.mu.TryLock() {
		return false
	}
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == 0 {
		return false
	}
	nextMask := m
	progressed := false
	for rem := m; rem != 0; {
		idx := bits.TrailingZeros64(rem)
		bit := uint64(1) << idx
		rem &^= bit
		w := s.slots[idx]
		if w == nil {
			nextMask &^= bit
			continue
		}
		if atomic.LoadUint32(&w.slot.Doorbell)&^wire.DoorbellWaitBit != w.cmd || w.as.dead.Load() {
			s.slots[idx] = nil
			nextMask &^= bit
			progressed = true
			w.ch <- struct{}{}
		}
	}
	if nextMask != m {
		s.mask.Store(nextMask)
	}
	return progressed
}

// handoffOne wakes one registered waiter so it can immediately acquire the
// released spinner slot and keep polling any remaining waiters.
func (s *fastWaiterSet) handoffOne() {
	if s.mask.Load() == 0 {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == 0 {
		return
	}
	idx := bits.TrailingZeros64(m)
	w := s.slots[idx]
	s.slots[idx] = nil
	s.mask.Store(m &^ (uint64(1) << idx))
	if w != nil {
		w.ch <- struct{}{}
	}
}

// wakeAllTimedOut wakes every registered waiter with timedOut=true so they fall
// back to kernel FUTEX_WAIT + watchdog once the spinner exhausts its budget.
func (s *fastWaiterSet) wakeAllTimedOut() {
	if s.mask.Load() == 0 {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == 0 {
		return
	}
	for rem := m; rem != 0; {
		idx := bits.TrailingZeros64(rem)
		bit := uint64(1) << idx
		rem &^= bit
		w := s.slots[idx]
		s.slots[idx] = nil
		if w != nil {
			w.timedOut.Store(true)
			w.ch <- struct{}{}
		}
	}
	s.mask.Store(0)
}
