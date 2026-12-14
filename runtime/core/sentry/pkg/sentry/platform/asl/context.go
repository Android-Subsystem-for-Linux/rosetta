//go:build arm64

package asl

import (
	"errors"
	"fmt"
	"sync/atomic"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/asl/wire"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	pkgcontext "gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/platform/interrupt"
)

const (
	contextPreemptTimeout = 10 * time.Millisecond
	contextCheckupTimeout = 5 * time.Second
	stuckContextTimeout   = 30 * time.Second
	hostStallThreshold    = time.Second
	sampleMask            = 63
	spinSampleBatch       = 64
)

// Context implements platform.Context for the asl platform.
type Context struct {
	platform.NoCPUNumbers

	platform   *Platform
	signalInfo linux.SignalInfo
	interrupt  interrupt.Forwarder

	// slot is written on the Task goroutine and read by NotifyInterrupt from any goroutine.
	slot atomic.Pointer[contextSlot]

	needRestoreFPState  bool
	needToPullFullState bool

	lastWasSyscall bool
	lastRegs       linux.PtraceRegs
	lastTLS        uint64
	sampleCounter  uint32
}

// PullFullState implements platform.Context.PullFullState.
func (c *Context) PullFullState(as platform.AddressSpace, ac *arch.Context64) error {
	if !c.needToPullFullState {
		return nil
	}
	target := as.(*AddressSpace)
	sc := c.slot.Load()
	if sc == nil || sc.as != target {
		panic("asl: PullFullState called for context not active in address space")
	}
	dst := unsafe.Slice(ac.FloatingPointData().BytePointer(), c.platform.fpStateLen)
	copy(dst, sc.raw.FPState[:])
	c.needToPullFullState = false
	return nil
}

// FullStateChanged implements platform.Context.FullStateChanged.
func (c *Context) FullStateChanged() {
	c.needRestoreFPState = true
	c.needToPullFullState = false
}

// Interrupt implements platform.Context.Interrupt.
func (c *Context) Interrupt() {
	c.interrupt.NotifyInterrupt()
}

// Preempt implements platform.Context.Preempt.
func (*Context) Preempt() {}

// NotifyInterrupt implements interrupt.Receiver.NotifyInterrupt.
func (c *Context) NotifyInterrupt() {
	if sc := c.slot.Load(); sc != nil {
		sc.NotifyInterrupt()
	}
}

// Release implements platform.Context.Release.
func (c *Context) Release() {
	if sc := c.slot.Swap(nil); sc != nil {
		sc.as.releaseSlot(sc)
	}
	c.lastWasSyscall = false
}

// PrepareSleep implements platform.Context.PrepareSleep.
func (c *Context) PrepareSleep() {
	sc := c.slot.Load()
	if sc == nil || sc.sleeping {
		return
	}
	sc.sleeping = true
	sc.as.decAwakeContexts()
}

// PrepareUninterruptibleSleep implements platform.Context.PrepareUninterruptibleSleep.
func (*Context) PrepareUninterruptibleSleep() {}

// PrepareStop implements platform.Context.PrepareStop.
func (c *Context) PrepareStop() {
	c.PrepareSleep()
}

// PrepareExecve implements platform.Context.PrepareExecve.
func (*Context) PrepareExecve() {}

// PrepareExit implements platform.Context.PrepareExit.
func (*Context) PrepareExit() {}

func (c *Context) activateIn(as *AddressSpace) (*contextSlot, error) {
	sc := c.slot.Load()
	if sc != nil && sc.as == as {
		return sc, nil
	}
	if old := c.slot.Swap(nil); old != nil {
		old.as.releaseSlot(old)
	}
	next, err := as.allocSlot()
	if err != nil {
		return nil, err
	}
	c.needRestoreFPState = true
	c.lastWasSyscall = false
	c.slot.Store(next)
	return next, nil
}

// Switch implements platform.Context.Switch.
func (c *Context) Switch(ctx pkgcontext.Context, mm platform.MemoryManager, ac *arch.Context64, _ int32) (*linux.SignalInfo, hostarch.AccessType, error) {
	as := mm.AddressSpace().(*AddressSpace)
	if as.dead.Load() {
		return nil, hostarch.NoAccess, errDeadSubprocessContext
	}
	sc, err := c.activateIn(as)
	if err != nil {
		if errors.Is(err, errDeadSubprocess) {
			return nil, hostarch.NoAccess, errDeadSubprocessContext
		}
		return nil, hostarch.NoAccess, err
	}

	for {
		isSyscall, at, ctxErr := c.switchOnce(as, sc, ac)
		if ctxErr != nil {
			return nil, hostarch.NoAccess, ctxErr
		}
		if isSyscall {
			return nil, hostarch.NoAccess, nil
		}
		si := c.signalInfo
		if linux.Signal(si.Signo) == linux.SIGSEGV && platform.TryCPUIDEmulate(ctx, mm, ac) {
			continue
		}
		return &si, at, platform.ErrContextSignal
	}
}

func (c *Context) switchOnce(as *AddressSpace, sc *contextSlot, ac *arch.Context64) (bool, hostarch.AccessType, *platform.ContextError) {
	// Check for pending interrupts before touching shared state or consuming needRestoreFPState.
	if !c.interrupt.Enable() {
		c.signalInfo = linux.SignalInfo{Signo: int32(platform.SignalInterrupt)}
		return false, hostarch.NoAccess, nil
	}
	defer func() {
		c.interrupt.Disable()
		sc.clearInterrupt()
	}()

	if sc.sleeping {
		sc.sleeping = false
		as.incAwakeContexts()
	}

	cmd, err := c.submit(as, sc, ac)
	if err != nil {
		return false, hostarch.NoAccess, toContextError(err)
	}
	if err := c.waitForCompletion(as, sc, cmd); err != nil {
		return false, hostarch.NoAccess, toContextError(err)
	}
	return c.collectResult(sc, ac)
}

func (c *Context) submit(as *AddressSpace, sc *contextSlot, ac *arch.Context64) (uint32, error) {
	raw := sc.raw
	cur := atomic.LoadUint32(&raw.Doorbell)
	state := cur &^ wire.DoorbellWaitBit
	if state == wire.DoorbellUnexpectedDeath || as.dead.Load() {
		return 0, errDeadSubprocess
	}
	if state == wire.DoorbellDetachingSyscall || state == wire.DoorbellDetachingFault {
		var err error
		state, err = as.waitDetaching(raw)
		if err != nil {
			return 0, err
		}
	}

	regs := &ac.StateData().Regs.PtraceRegs
	tls := uint64(ac.TLS())
	sample := (c.sampleCounter & sampleMask) == 0
	c.sampleCounter++
	flags := uint32(0)
	if sample {
		flags |= wire.FlagSampleTicks
	}
	if c.needRestoreFPState {
		flags |= wire.FlagFPDirty
	}

	// Fast affine return: only x0 changed since the previous syscall on the same affine thread.
	if state == wire.DoorbellDoneSyscallAffine && c.canAffineRet(regs, tls) {
		raw.RetVal = regs.Regs[0]
		raw.Flags = flags
		sc.startWaitingTS = sampleStartTS(sample)
		if atomic.CompareAndSwapUint32(&raw.Doorbell, wire.DoorbellDoneSyscallAffine, wire.DoorbellRunAffineRet) {
			return wire.DoorbellRunAffineRet, nil
		}
		state = atomic.LoadUint32(&raw.Doorbell) &^ wire.DoorbellWaitBit
		if state == wire.DoorbellDetachingSyscall || state == wire.DoorbellDetachingFault {
			var err error
			state, err = as.waitDetaching(raw)
			if err != nil {
				return 0, err
			}
		}
	}

	// Write full register state (and FPState if dirty) before either RUN_AFFINE_FULL or RUN_QUEUED.
	raw.Regs = *regs
	raw.TLS = tls
	if c.needRestoreFPState {
		src := unsafe.Slice(ac.FloatingPointData().BytePointer(), c.platform.fpStateLen)
		copy(raw.FPState[:], src)
	}
	raw.Flags = flags
	c.needRestoreFPState = false
	sc.startWaitingTS = sampleStartTS(sample)

	if state == wire.DoorbellDoneSyscallAffine || state == wire.DoorbellDoneFaultAffine {
		if atomic.CompareAndSwapUint32(&raw.Doorbell, state, wire.DoorbellRunAffineFull) {
			return wire.DoorbellRunAffineFull, nil
		}
		state = atomic.LoadUint32(&raw.Doorbell) &^ wire.DoorbellWaitBit
		if state == wire.DoorbellDetachingSyscall || state == wire.DoorbellDetachingFault {
			var err error
			state, err = as.waitDetaching(raw)
			if err != nil {
				return 0, err
			}
		}
	}
	if state == wire.DoorbellUnexpectedDeath || as.dead.Load() {
		return 0, errDeadSubprocess
	}

	atomic.StoreUint32(&raw.Doorbell, wire.DoorbellRunQueued)
	if err := as.queue.push(sc.cid, &as.dead); err != nil {
		return 0, err
	}
	return wire.DoorbellRunQueued, nil
}

func (c *Context) canAffineRet(regs *linux.PtraceRegs, tls uint64) bool {
	if !c.lastWasSyscall || c.needRestoreFPState || tls != c.lastTLS {
		return false
	}
	expected := c.lastRegs
	expected.Regs[0] = regs.Regs[0]
	return *regs == expected
}

func sampleStartTS(sample bool) uint64 {
	if !sample {
		return 0
	}
	return uint64(cputicks())
}

func (c *Context) waitForCompletion(as *AddressSpace, sc *contextSlot, cmd uint32) error {
	if as.dead.Load() {
		return errDeadSubprocess
	}
	p := c.platform
	slowPath := true
	if !p.disableFastPath && p.tryAcquireSpinner() {
		completed, err := c.spinWait(as, sc, cmd)
		p.releaseSpinner()
		if err != nil {
			return err
		}
		slowPath = !completed
	}
	if slowPath {
		if cmd == wire.DoorbellRunQueued && !sc.isAcked() {
			as.ensureExecThread()
		}
		if err := c.sleepOnDoorbell(as, sc, cmd); err != nil {
			return err
		}
	}
	c.recordSpinSample(sc, slowPath)
	return nil
}

func (c *Context) spinWait(as *AddressSpace, sc *contextSlot, cmd uint32) (bool, error) {
	raw := sc.raw
	// First batch runs with zero ISB+cntvct overhead; fast syscalls finish here.
	for range spinSampleBatch {
		if atomic.LoadUint32(&raw.Doorbell)&^wire.DoorbellWaitBit != cmd {
			return true, nil
		}
		spinloop()
	}
	if as.dead.Load() {
		return false, errDeadSubprocess
	}

	p := c.platform
	spinStart := sc.startWaitingTS
	if spinStart == 0 {
		spinStart = uint64(cputicks())
	}
	limit := 2 * p.spin.timeout()
	kicked := cmd != wire.DoorbellRunQueued

	for {
		for range spinSampleBatch {
			if atomic.LoadUint32(&raw.Doorbell)&^wire.DoorbellWaitBit != cmd {
				return true, nil
			}
			spinloop()
		}
		if as.dead.Load() {
			return false, errDeadSubprocess
		}
		now := uint64(cputicks())
		elapsed := uint64(0)
		if now > spinStart {
			elapsed = now - spinStart
		}
		if !kicked && elapsed >= p.handshakeTicks {
			kicked = true
			if !sc.isAcked() {
				as.ensureExecThread()
			}
		}
		if elapsed >= limit {
			return false, nil
		}
	}
}

func (c *Context) sleepOnDoorbell(as *AddressSpace, sc *contextSlot, cmd uint32) error {
	err := c.sleepOnDoorbellWithTimeout(as, sc, cmd, stuckContextTimeout, contextCheckupTimeout)
	if errors.Is(err, errStuckContext) {
		log.TracebackAll(fmt.Sprintf("asl context cid=%d is stuck; killing executor", sc.cid))
		as.kill()
		return errDeadSubprocess
	}
	if errors.Is(err, unix.ESRCH) {
		log.Warningf("asl executor thread disappeared on cid=%d; killing executor", sc.cid)
		as.kill()
		return errDeadSubprocess
	}
	return err
}

func (*Context) sleepOnDoorbellWithTimeout(as *AddressSpace, sc *contextSlot, cmd uint32, stuckTimeout, checkupTimeout time.Duration) error {
	raw := sc.raw
	sleep := contextPreemptTimeout
	timeout := unix.NsecToTimespec(sleep.Nanoseconds())
	interruptsSent := 0
	var now, deadline time.Time

	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		if cur&^wire.DoorbellWaitBit != cmd {
			return nil
		}
		if as.dead.Load() {
			return errDeadSubprocess
		}
		waitVal := cmd | wire.DoorbellWaitBit
		if cur&wire.DoorbellWaitBit == 0 {
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cmd, waitVal) {
				continue
			}
		}
		if as.dead.Load() {
			return errDeadSubprocess
		}

		errno := futexWait(&raw.Doorbell, waitVal, &timeout)
		if atomic.LoadUint32(&raw.Doorbell)&^wire.DoorbellWaitBit != cmd {
			return nil
		}
		if errno != 0 && errno != unix.ETIMEDOUT {
			return fmt.Errorf("asl doorbell futex wait: %w", errno)
		}

		prev := now
		now = time.Now()
		if prev.IsZero() {
			deadline = now.Add(stuckTimeout)
		} else if stall := now.Sub(prev) - sleep; stall > hostStallThreshold {
			deadline = deadline.Add(stall)
			if checkupDeadline := now.Add(checkupTimeout); checkupDeadline.After(deadline) {
				deadline = checkupDeadline
			}
		}
		if errno == 0 {
			continue
		}
		if !as.alive() {
			return errDeadSubprocess
		}
		if interruptsSent > 0 && now.After(deadline) {
			if atomic.LoadUint32(&raw.Doorbell)&^wire.DoorbellWaitBit != cmd {
				return nil
			}
			return errStuckContext
		}
		if !sc.isAcked() {
			as.ensureExecThread()
			continue
		}
		if as.queue.isEmpty() {
			continue
		}
		if err := sc.interrupt(); err != nil {
			if atomic.LoadUint32(&raw.Doorbell)&^wire.DoorbellWaitBit != cmd {
				return nil
			}
			return err
		}
		if interruptsSent == 0 {
			if checkupDeadline := now.Add(checkupTimeout); checkupDeadline.After(deadline) {
				deadline = checkupDeadline
			}
			sleep = checkupTimeout
			timeout = unix.NsecToTimespec(sleep.Nanoseconds())
		}
		interruptsSent++
	}
}

func (c *Context) recordSpinSample(sc *contextSlot, slowPath bool) {
	if !slowPath && sc.startWaitingTS == 0 {
		return
	}
	doneTicks := atomic.LoadUint64(&sc.raw.DoneTicks)
	var woke uint64
	if slowPath && doneTicks != 0 {
		now := uint64(cputicks())
		if now > doneTicks {
			woke = now - doneTicks
		}
	}
	var waited uint64
	if sc.startWaitingTS != 0 && doneTicks > sc.startWaitingTS {
		waited = doneTicks - sc.startWaitingTS
	}
	c.platform.spin.record(waited, woke)
}

func (c *Context) collectResult(sc *contextSlot, ac *arch.Context64) (bool, hostarch.AccessType, *platform.ContextError) {
	raw := sc.raw
	state := atomic.LoadUint32(&raw.Doorbell) &^ wire.DoorbellWaitBit
	if state == wire.DoorbellUnexpectedDeath {
		return false, hostarch.NoAccess, errDeadSubprocessContext
	}

	regs := &ac.StateData().Regs
	regs.PtraceRegs = raw.Regs
	if !ac.SetTLS(uintptr(raw.TLS)) {
		panic(fmt.Sprintf("asl: ac.SetTLS(%#x) failed", raw.TLS))
	}
	c.needToPullFullState = true

	switch state {
	case wire.DoorbellDoneSyscallAffine, wire.DoorbellDetachingSyscall, wire.DoorbellDoneSyscallDetached:
		c.lastRegs = regs.PtraceRegs
		c.lastTLS = raw.TLS
		c.lastWasSyscall = true
		return true, hostarch.NoAccess, nil
	case wire.DoorbellDoneFaultAffine, wire.DoorbellDetachingFault, wire.DoorbellDoneFaultDetached:
		c.lastWasSyscall = false
		c.signalInfo = raw.SignalInfo
		at := hostarch.NoAccess
		if c.signalInfo.Signo == int32(linux.SIGSEGV) &&
			(c.signalInfo.Code == linux.SEGV_MAPERR || c.signalInfo.Code == linux.SEGV_ACCERR) {
			at = hostarch.ESRAccessType(raw.SigError)
		}
		return false, at, nil
	default:
		return false, hostarch.NoAccess, corruptedSharedMemoryErr(fmt.Sprintf("unknown doorbell state %d", state))
	}
}

func toContextError(err error) *platform.ContextError {
	if errors.Is(err, errDeadSubprocess) {
		return errDeadSubprocessContext
	}
	var ctxErr *platform.ContextError
	if errors.As(err, &ctxErr) {
		return ctxErr
	}
	return corruptedSharedMemoryErr(err.Error())
}
