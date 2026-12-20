//go:build arm64

package asl

import (
	"errors"
	"fmt"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const detachSpinIters = 64

// contextSlot owns one ContextSlot index within an AddressSpace.
type contextSlot struct {
	as             *AddressSpace
	raw            *hosted.ContextSlot
	cid            uint32
	sleeping       bool
	startWaitingTS uint64
}

func (sc *contextSlot) isAcked() bool {
	return atomic.LoadUint32(&sc.raw.OwnerTID) != hosted.InvalidThreadID
}

func (sc *contextSlot) setInterrupt() {
	atomic.StoreUint32(&sc.raw.Interrupt, 1)
}

func (sc *contextSlot) clearInterrupt() {
	if atomic.LoadUint32(&sc.raw.Interrupt) != 0 {
		atomic.StoreUint32(&sc.raw.Interrupt, 0)
	}
}

// interrupt notifies the execution thread currently bound to this slot.
func (sc *contextSlot) interrupt() error {
	sc.setInterrupt()
	owner := atomic.LoadUint32(&sc.raw.OwnerTID)
	if owner == hosted.InvalidThreadID {
		return nil
	}
	if owner >= uint32(sc.as.platform.nativeThreads) {
		return fmt.Errorf("invalid owner thread id %d", owner)
	}
	return sc.as.interruptThread(owner)
}

// NotifyInterrupt implements interrupt.Receiver.NotifyInterrupt.
func (sc *contextSlot) NotifyInterrupt() {
	if err := sc.interrupt(); errors.Is(err, unix.ESRCH) {
		log.Warningf("asl: executor thread gone while interrupting cid=%d; killing address space", sc.cid)
		sc.as.kill()
	} else if err != nil {
		log.Warningf("asl: unexpected error interrupting cid=%d: %v", sc.cid, err)
	}
}

func (as *AddressSpace) allocSlot() (*contextSlot, error) {
	for {
		as.slotMu.Lock()
		if as.dead.Load() {
			as.slotMu.Unlock()
			return nil, errDeadSubprocess
		}
		as.reapDrainingLocked()
		if n := len(as.slotFree); n > 0 {
			cid := as.slotFree[n-1]
			as.slotFree = as.slotFree[:n-1]
			as.slotMu.Unlock()
			return as.bindSlot(cid), nil
		}
		if as.allocatedSlots < hosted.MaxContexts {
			cid := as.allocatedSlots
			as.allocatedSlots++
			raw := &as.slots[cid]
			atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellIdle)
			atomic.StoreUint32(&raw.Flags, 0)
			atomic.StoreUint32(&raw.Interrupt, 0)
			atomic.StoreUint32(&raw.OwnerTID, hosted.InvalidThreadID)
			atomic.StoreUint32(&raw.LastOwnerTID, hosted.InvalidThreadID)
			as.slotMu.Unlock()
			return as.bindSlot(cid), nil
		}
		if len(as.draining) == 0 {
			as.slotMu.Unlock()
			return nil, &platform.ContextError{
				Err:   fmt.Errorf("asl: context slots exhausted (%d)", hosted.MaxContexts),
				Errno: unix.EAGAIN,
			}
		}
		waitCID := as.draining[0]
		as.slotMu.Unlock()
		if err := as.waitDetaching(&as.slots[waitCID]); err != nil {
			return nil, err
		}
	}
}

func (as *AddressSpace) bindSlot(cid uint32) *contextSlot {
	as.incRef()
	return &contextSlot{
		as:       as,
		raw:      &as.slots[cid],
		cid:      cid,
		sleeping: true,
	}
}

func (as *AddressSpace) reapDrainingLocked() {
	if len(as.draining) == 0 {
		return
	}
	kept := as.draining[:0]
	for _, cid := range as.draining {
		raw := &as.slots[cid]
		state := atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
		switch state {
		case hosted.DoorbellIdle, hosted.DoorbellDoneSyscallDetached, hosted.DoorbellDoneFaultDetached:
			atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellIdle)
			atomic.StoreUint32(&raw.OwnerTID, hosted.InvalidThreadID)
			atomic.StoreUint32(&raw.LastOwnerTID, hosted.InvalidThreadID)
			atomic.StoreUint32(&raw.Interrupt, 0)
			as.slotFree = append(as.slotFree, cid)
		case hosted.DoorbellUnexpectedDeath:
			// AddressSpace is dead; discard slot.
		default:
			kept = append(kept, cid)
		}
	}
	as.draining = kept
}

func (as *AddressSpace) releaseSlot(sc *contextSlot) {
	if !sc.sleeping {
		sc.sleeping = true
		as.decAwakeContexts()
	}
	raw := sc.raw
	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		state := cur &^ hosted.DoorbellWaitBit
		switch state {
		case hosted.DoorbellIdle, hosted.DoorbellDoneSyscallDetached, hosted.DoorbellDoneFaultDetached:
			as.slotMu.Lock()
			if !as.dead.Load() {
				atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellIdle)
				atomic.StoreUint32(&raw.OwnerTID, hosted.InvalidThreadID)
				atomic.StoreUint32(&raw.LastOwnerTID, hosted.InvalidThreadID)
				atomic.StoreUint32(&raw.Interrupt, 0)
				as.slotFree = append(as.slotFree, sc.cid)
			}
			as.slotMu.Unlock()
		case hosted.DoorbellDoneSyscallAffine:
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cur, hosted.DoorbellDetachingSyscall) {
				continue
			}
			as.slotMu.Lock()
			as.draining = append(as.draining, sc.cid)
			as.slotMu.Unlock()
		case hosted.DoorbellDoneFaultAffine:
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cur, hosted.DoorbellDetachingFault) {
				continue
			}
			as.slotMu.Lock()
			as.draining = append(as.draining, sc.cid)
			as.slotMu.Unlock()
		case hosted.DoorbellDetachingSyscall, hosted.DoorbellDetachingFault:
			// Executor already initiated detach; never return to slotFree until DONE_*_DETACHED.
			as.slotMu.Lock()
			as.draining = append(as.draining, sc.cid)
			as.slotMu.Unlock()
		case hosted.DoorbellUnexpectedDeath:
			// Dead address space; discard.
		default:
			// Unreachable for an idle released context unless corrupted; park in draining.
			as.slotMu.Lock()
			as.draining = append(as.draining, sc.cid)
			as.slotMu.Unlock()
		}
		break
	}
	as.decRef(as.releaseToPool)
}

// waitDetaching waits for the affine execution thread to complete its
// DETACHING_* -> DONE_*_DETACHED transition (or for markDead).
func (as *AddressSpace) waitDetaching(raw *hosted.ContextSlot) error {
	for range detachSpinIters {
		cur := atomic.LoadUint32(&raw.Doorbell)
		state := cur &^ hosted.DoorbellWaitBit
		if state == hosted.DoorbellUnexpectedDeath || as.dead.Load() {
			return errDeadSubprocess
		}
		if state != hosted.DoorbellDetachingSyscall && state != hosted.DoorbellDetachingFault {
			return nil
		}
		spinloop()
	}

	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		state := cur &^ hosted.DoorbellWaitBit
		if state == hosted.DoorbellUnexpectedDeath || as.dead.Load() {
			return errDeadSubprocess
		}
		if state != hosted.DoorbellDetachingSyscall && state != hosted.DoorbellDetachingFault {
			return nil
		}
		waitVal := state | hosted.DoorbellWaitBit
		if cur&hosted.DoorbellWaitBit == 0 {
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cur, waitVal) {
				continue
			}
		}
		if as.dead.Load() {
			return errDeadSubprocess
		}
		if errno := futexWait(&raw.Doorbell, waitVal, nil); errno != 0 {
			return fmt.Errorf("asl detach futex wait: %w", errno)
		}
	}
}

// resetForReuse sweeps all previously allocated slots (0..allocatedSlots only,
// never faulting untouched pages) after full_guest_unmap has drained every thread.
func (as *AddressSpace) resetForReuse() {
	as.slotMu.Lock()
	defer as.slotMu.Unlock()
	if len(as.draining) > 0 {
		as.slotFree = append(as.slotFree, as.draining...)
		as.draining = as.draining[:0]
	}
	for i := range as.allocatedSlots {
		raw := &as.slots[i]
		atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellIdle)
		atomic.StoreUint32(&raw.Flags, 0)
		atomic.StoreUint32(&raw.Interrupt, 0)
		atomic.StoreUint32(&raw.OwnerTID, hosted.InvalidThreadID)
		atomic.StoreUint32(&raw.LastOwnerTID, hosted.InvalidThreadID)
	}
}
