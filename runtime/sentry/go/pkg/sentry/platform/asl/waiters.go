//go:build arm64

package asl

import (
	"math/bits"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
)

const (
	maxFastWaiters = 64

	waiterPending   uint32 = 0
	waiterCompleted uint32 = 1
	waiterTimedOut  uint32 = 2
	waiterHandoff   uint32 = 3

	// After two consecutive slow sleeps, a CPU-bound Context bypasses spinning
	// and fastWaiterSet until a fast return re-enables spinning.
	spinMissThreshold = 2
)

// fastWaiter lets a hot Task goroutine share the active spinner's userspace
// polling loop while spinActive == 1, bounded by an immutable per-waiter
// deadline so stale waiters never chain fresh spin budgets on handoff.
type fastWaiter struct {
	as       *AddressSpace
	slot     *hosted.ContextSlot
	cmd      uint32
	deadline uint64
	ch       chan struct{}
	outcome  atomic.Uint32
}

type fastWaiterSet struct {
	mask  atomic.Uint64
	mu    sync.Mutex
	slots [maxFastWaiters]*fastWaiter
}

func deadlineExpired(now, deadline uint64) bool {
	return now != 0 && deadline != 0 && int64(now-deadline) >= 0
}

func (s *fastWaiterSet) hasWaiters() bool {
	return s.mask.Load() != 0
}

func (s *fastWaiterSet) add(w *fastWaiter) int {
	w.outcome.Store(waiterPending)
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

// poll checks all registered waiters without blocking if the lock is busy,
// waking completed/dead waiters and evicting any whose deadline has expired
// (when now != 0).
func (s *fastWaiterSet) poll(now uint64) {
	if s.mask.Load() == 0 {
		return
	}
	if !s.mu.TryLock() {
		return
	}
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == 0 {
		return
	}
	nextMask := m
	for rem := m; rem != 0; {
		idx := bits.TrailingZeros64(rem)
		bit := uint64(1) << idx
		rem &^= bit
		w := s.slots[idx]
		if w == nil {
			nextMask &^= bit
			continue
		}
		if atomic.LoadUint32(&w.slot.Doorbell)&^hosted.DoorbellWaitBit != w.cmd || w.as.dead.Load() {
			s.slots[idx] = nil
			nextMask &^= bit
			w.outcome.Store(waiterCompleted)
			w.ch <- struct{}{}
			continue
		}
		if deadlineExpired(now, w.deadline) {
			s.slots[idx] = nil
			nextMask &^= bit
			w.outcome.Store(waiterTimedOut)
			w.ch <- struct{}{}
		}
	}
	if nextMask != m {
		s.mask.Store(nextMask)
	}
}

// handoffOne sweeps completed and expired waiters and wakes at most one
// remaining unexpired waiter to take over the released spinner slot for its
// remaining budget.
func (s *fastWaiterSet) handoffOne(now uint64) {
	if s.mask.Load() == 0 {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	m := s.mask.Load()
	if m == 0 {
		return
	}
	nextMask := m
	var handoff *fastWaiter
	for rem := m; rem != 0; {
		idx := bits.TrailingZeros64(rem)
		bit := uint64(1) << idx
		rem &^= bit
		w := s.slots[idx]
		if w == nil {
			nextMask &^= bit
			continue
		}
		if atomic.LoadUint32(&w.slot.Doorbell)&^hosted.DoorbellWaitBit != w.cmd || w.as.dead.Load() {
			s.slots[idx] = nil
			nextMask &^= bit
			w.outcome.Store(waiterCompleted)
			w.ch <- struct{}{}
			continue
		}
		if deadlineExpired(now, w.deadline) {
			s.slots[idx] = nil
			nextMask &^= bit
			w.outcome.Store(waiterTimedOut)
			w.ch <- struct{}{}
			continue
		}
		if handoff == nil {
			s.slots[idx] = nil
			nextMask &^= bit
			handoff = w
		}
	}
	if nextMask != m {
		s.mask.Store(nextMask)
	}
	if handoff != nil {
		handoff.outcome.Store(waiterHandoff)
		handoff.ch <- struct{}{}
	}
}

func (c *Context) waitForCompletion(as *AddressSpace, sc *contextSlot, cmd uint32) error {
	if as.dead.Load() {
		return errDeadSubprocess
	}
	p := c.platform
	slowPath := true
	waitStart := sc.startWaitingTS
	if !p.disableFastPath && c.spinMisses < spinMissThreshold {
		var err error
		slowPath, waitStart, err = c.waitFastPath(as, sc, cmd, waitStart)
		if err != nil {
			return err
		}
	} else if atomic.LoadUint32(&sc.raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
		slowPath = false
	}

	slept := false
	if slowPath {
		if !p.disableFastPath && waitStart == 0 {
			waitStart = uint64(cputicks())
		}
		if cmd == hosted.DoorbellRunQueued && !sc.isAcked() {
			as.ensureExecThread()
		}
		var err error
		slept, err = c.sleepOnDoorbell(as, sc, cmd)
		if err != nil {
			return err
		}
	}
	c.recordWaitOutcome(sc, slowPath, slept, waitStart)
	return nil
}

func (c *Context) waitFastPath(as *AddressSpace, sc *contextSlot, cmd uint32, waitStart uint64) (bool, uint64, error) {
	p := c.platform
	var deadline uint64
	for {
		if p.tryAcquireSpinner() {
			completed, startedAt, err := c.spinWait(as, sc, cmd, deadline)
			p.releaseSpinner()
			if err != nil {
				return true, waitStart, err
			}
			if waitStart == 0 {
				waitStart = startedAt
			}
			return !completed, waitStart, nil
		}
		if atomic.LoadUint32(&sc.raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return false, waitStart, nil
		}
		if deadline == 0 {
			now := uint64(cputicks())
			if waitStart == 0 {
				waitStart = now
			}
			deadline = now + p.spin.timeout()
			if deadline == 0 {
				deadline = 1
			}
		} else if deadlineExpired(uint64(cputicks()), deadline) {
			return true, waitStart, nil
		}
		completed, retry, err := c.waitViaSpinner(as, sc, cmd, deadline)
		if err != nil {
			return true, waitStart, err
		}
		if completed {
			return false, waitStart, nil
		}
		if !retry {
			return true, waitStart, nil
		}
	}
}

// waitViaSpinner registers this Context onto the active spinner's userspace
// poll set with an immutable deadline until completion, handoff, or expiration.
func (c *Context) waitViaSpinner(as *AddressSpace, sc *contextSlot, cmd uint32, deadline uint64) (completed, retry bool, err error) {
	raw := sc.raw
	if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
		return true, false, nil
	}
	if as.dead.Load() {
		return false, false, errDeadSubprocess
	}
	if cmd == hosted.DoorbellRunQueued && !sc.isAcked() {
		as.ensureExecThread()
	}
	w := &c.waiter
	if w.ch == nil {
		w.ch = make(chan struct{}, 1)
	}
	w.as = as
	w.slot = raw
	w.cmd = cmd
	w.deadline = deadline
	p := c.platform
	idx := p.waiters.add(w)
	if idx < 0 {
		return false, false, nil
	}
	// StoreLoad pair with releaseSpinner(): if the spinner exited right as we
	// registered, reclaim our slot and retry acquiring the spinner token.
	if p.spinActive.Load() == 0 && p.waiters.removeIfPresent(idx, w) {
		return false, true, nil
	}
	<-w.ch
	outcome := w.outcome.Load()
	done := atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd
	dead := as.dead.Load()
	if done || dead {
		// Only the waiter that received the spinner handoff baton forwards it.
		if outcome == waiterHandoff && p.spinActive.Load() == 0 && p.waiters.hasWaiters() {
			p.waiters.handoffOne(uint64(cputicks()))
		}
		if done {
			return true, false, nil
		}
		return false, false, errDeadSubprocess
	}
	if outcome == waiterTimedOut {
		return false, false, nil
	}
	if now := uint64(cputicks()); deadlineExpired(now, deadline) {
		if outcome == waiterHandoff && p.spinActive.Load() == 0 && p.waiters.hasWaiters() {
			p.waiters.handoffOne(now)
		}
		return false, false, nil
	}
	return false, true, nil
}

func (c *Context) spinWait(as *AddressSpace, sc *contextSlot, cmd uint32, deadline uint64) (bool, uint64, error) {
	raw := sc.raw
	p := c.platform
	// First batch runs with zero ISB+cntvct overhead; fast syscalls finish here.
	for i := range spinSampleBatch {
		if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return true, 0, nil
		}
		if (i&7) == 7 && p.waiters.hasWaiters() {
			p.waiters.poll(0)
		}
		spinloop()
	}
	if as.dead.Load() {
		return false, 0, errDeadSubprocess
	}

	spinStart := sc.startWaitingTS
	if spinStart == 0 {
		spinStart = uint64(cputicks())
	}
	kicked := cmd != hosted.DoorbellRunQueued || deadline != 0
	if deadline == 0 {
		deadline = spinStart + p.spin.timeout()
		if deadline == 0 {
			deadline = 1
		}
	}

	for {
		for i := range spinSampleBatch {
			if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
				return true, spinStart, nil
			}
			if (i&7) == 7 && p.waiters.hasWaiters() {
				p.waiters.poll(0)
			}
			spinloop()
		}
		if as.dead.Load() {
			return false, spinStart, errDeadSubprocess
		}
		now := uint64(cputicks())
		if p.waiters.hasWaiters() {
			p.waiters.poll(now)
		}
		if !kicked && now > spinStart && now-spinStart >= p.handshakeTicks {
			kicked = true
			if !sc.isAcked() {
				as.ensureExecThread()
			}
		}
		if deadlineExpired(now, deadline) {
			return false, spinStart, nil
		}
	}
}

func (c *Context) recordWaitOutcome(sc *contextSlot, slowPath, slept bool, waitStart uint64) {
	p := c.platform
	if p.disableFastPath {
		return
	}
	if !slowPath || !slept {
		// Completed on spin path or before WaitBit was published: stay hot.
		c.spinMisses = 0
		if sc.startWaitingTS == 0 {
			return
		}
		doneTicks := atomic.LoadUint64(&sc.raw.DoneTicks)
		if doneTicks >= sc.startWaitingTS {
			p.spin.record(max(uint64(1), doneTicks-sc.startWaitingTS), 0)
		}
		return
	}
	// WaitBit was published before completion, so executor wrote fresh DoneTicks.
	doneTicks := atomic.LoadUint64(&sc.raw.DoneTicks)
	var woke, waited uint64
	if doneTicks != 0 {
		now := uint64(cputicks())
		if now > doneTicks {
			woke = now - doneTicks
		}
		if waitStart != 0 && doneTicks >= waitStart {
			waited = max(uint64(1), doneTicks-waitStart)
		}
	}
	p.spin.record(waited, woke)
	if waited != 0 && waited <= p.spin.timeout() {
		c.spinMisses = 0
	} else if c.spinMisses < spinMissThreshold {
		c.spinMisses++
	}
}
