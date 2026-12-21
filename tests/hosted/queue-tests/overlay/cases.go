//go:build arm64

package asl

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
)

func (f *shimQueueFixture) round(deadline context.Context, round int, reuse string) error {
	sc, expected := f.prepare(round, reuse)
	raw := sc.raw
	if f.event == "interrupt" {
		sc.setInterrupt()
	}

	var cmd uint32
	if reuse == "affine" {
		state := atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
		if state == hosted.DoorbellDetachingSyscall || state == hosted.DoorbellDetachingFault {
			if err := f.as.waitDetaching(raw); err != nil {
				return err
			}
			state = atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
		}
		if state == hosted.DoorbellDoneSyscallAffine || state == hosted.DoorbellDoneFaultAffine {
			if atomic.CompareAndSwapUint32(&raw.Doorbell, state, hosted.DoorbellRunAffineFull) {
				cmd = hosted.DoorbellRunAffineFull
				f.affineHits++
			} else {
				state = atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
				if state == hosted.DoorbellDetachingSyscall || state == hosted.DoorbellDetachingFault {
					if err := f.as.waitDetaching(raw); err != nil {
						return err
					}
					state = atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
				}
			}
		}
		if cmd == 0 {
			if state == hosted.DoorbellUnexpectedDeath || f.as.dead.Load() {
				return fmt.Errorf("peer died before context %d round %d", sc.cid, round)
			}
			atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellRunQueued)
			if err := f.as.queue.push(sc.cid, &f.as.dead, nil, nil); err != nil {
				return fmt.Errorf("dispatchQueue.push: %w", err)
			}
			cmd = hosted.DoorbellRunQueued
			f.queuedFallbacks++
		}
	} else {
		atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellRunQueued)
		if err := f.as.queue.push(sc.cid, &f.as.dead, nil, nil); err != nil {
			return fmt.Errorf("dispatchQueue.push: %w", err)
		}
		cmd = hosted.DoorbellRunQueued
	}

	if err := f.waitCompletion(deadline, sc, cmd); err != nil {
		return err
	}

	if raw.Regs != expected.regs {
		return fmt.Errorf("event %s context %d round %d full GPR/SP/PC/PSTATE differ: got=%+v want=%+v", f.event, sc.cid, round, raw.Regs, expected.regs)
	}
	if raw.TLS != expected.tls || raw.FPState != expected.fp {
		return fmt.Errorf("event %s context %d round %d TLS or complete FPState differs", f.event, sc.cid, round)
	}
	state := atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
	if err := f.checkEvent(sc, state, expected, round); err != nil {
		return err
	}
	if atomic.LoadUint64(&raw.DoneTicks) == 0 {
		return fmt.Errorf("context %d round %d missing sampled DoneTicks", sc.cid, round)
	}
	if atomic.LoadUint32(&raw.Interrupt) != 0 {
		return fmt.Errorf("context %d round %d unconsumed interrupt", sc.cid, round)
	}
	if reuse != "affine" {
		if atomic.LoadUint32(&raw.OwnerTID) != hosted.InvalidThreadID || atomic.LoadUint32(&raw.LastOwnerTID) != shimQueueThread {
			return fmt.Errorf("context %d round %d owner=%d last=%d want invalid/%d", sc.cid, round, atomic.LoadUint32(&raw.OwnerTID), atomic.LoadUint32(&raw.LastOwnerTID), shimQueueThread)
		}
	}
	if !f.as.queue.isEmpty() {
		return fmt.Errorf("queue not empty after context %d round %d", sc.cid, round)
	}
	wantedSource := make([]byte, 4096)
	for index, word := range f.code {
		binary.LittleEndian.PutUint32(wantedSource[index*4:], word)
	}
	if !bytes.Equal(f.data[f.codeOffset:f.codeOffset+4096], wantedSource) {
		return fmt.Errorf("peer changed source page")
	}
	return nil
}

func (f *shimQueueFixture) waitCompletion(deadline context.Context, sc *contextSlot, cmd uint32) error {
	raw := sc.raw
	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		if cur&^hosted.DoorbellWaitBit != cmd {
			return nil
		}
		if deadline.Err() != nil {
			return deadline.Err()
		}
		if f.as.dead.Load() {
			return fmt.Errorf("peer died while context %d was pending", sc.cid)
		}
		waitVal := cmd | hosted.DoorbellWaitBit
		if cur&hosted.DoorbellWaitBit == 0 {
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cmd, waitVal) {
				continue
			}
		}
		timeout := unix.NsecToTimespec((100 * time.Millisecond).Nanoseconds())
		errno := futexWait(&raw.Doorbell, waitVal, &timeout)
		if errno != 0 && errno != unix.ETIMEDOUT {
			return fmt.Errorf("real Go futexWait: %w", errno)
		}
	}
}
