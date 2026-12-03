//go:build arm64

package systrap

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"runtime"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"golang.org/x/sys/unix"
)

func (f *shimQueueFixture) round(deadline context.Context, round int, reuse string) error {
	sc, expected := f.prepare(round, reuse)
	sc.resetLatencyMeasures()
	f.process.incAwakeContexts()
	sc.disableSentryFastPath()
	if f.event == "interrupt" {
		sc.setInterrupt()
	}
	sc.setState(sysmsg.ContextStateNone)
	if err := f.queue.add(sc); err != nil {
		return err
	}
	sc.kicked = f.process.kickSysmsgThread()
	for sc.state() == sysmsg.ContextStateNone {
		if deadline.Err() != nil {
			return deadline.Err()
		}
		if f.process.dead.Load() {
			return fmt.Errorf("peer died while context %d was pending", sc.contextID)
		}
		timeout := unix.NsecToTimespec((100 * time.Millisecond).Nanoseconds())
		errno := sc.shared.SleepOnState(sysmsg.ContextStateNone, &timeout)
		if errno != 0 && errno != unix.ETIMEDOUT {
			return fmt.Errorf("real Go SleepOnState: %v", errno)
		}
	}
	for reuse == "released" && sc.threadID() != invalidThreadID {
		if deadline.Err() != nil {
			return deadline.Err()
		}
		if f.process.dead.Load() {
			return fmt.Errorf("peer died before context %d release", sc.contextID)
		}
		runtime.Gosched()
	}
	f.process.decAwakeContexts()
	shared := sc.shared
	if shared.Regs != expected.regs {
		return fmt.Errorf("event %s context %d round %d full GPR/SP/PC/PSTATE differ: got=%+v want=%+v", f.event, sc.contextID, round, shared.Regs, expected.regs)
	}
	if shared.TLS != expected.tls || shared.FPState != expected.fp {
		return fmt.Errorf("event %s context %d round %d TLS or complete FPState differs", f.event, sc.contextID, round)
	}
	if err := f.checkEvent(sc, expected, round); err != nil {
		return err
	}
	if shared.LastThreadID != shimQueueThread || !sc.isAcked() || shared.StateChangedTime < shared.AckedTime {
		return fmt.Errorf("context %d round %d owner or timestamps differ", sc.contextID, round)
	}
	if shared.FPStateChanged != 1 || atomic.LoadUint32(&shared.Interrupt) != 0 {
		return fmt.Errorf("context %d unexpected FP change marker or unconsumed interrupt", sc.contextID)
	}
	if f.message.Context != shimQueueStub+uint64(f.contextOffset)+uint64(sc.contextID)*uint64(sysmsg.AllocatedSizeofThreadContextStruct) {
		return fmt.Errorf("message context is not logical guest pointer")
	}
	if !f.queue.isEmpty() || f.queue.queuedContexts() != 0 || atomic.LoadUint32(&f.queue.numActiveContexts) != 0 || atomic.LoadUint32(&f.queue.numAwakeContexts) != 0 {
		return fmt.Errorf("queue counters did not settle after context %d", sc.contextID)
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
