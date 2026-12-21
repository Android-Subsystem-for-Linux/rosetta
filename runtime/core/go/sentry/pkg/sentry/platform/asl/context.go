//go:build arm64

package asl

import (
	"errors"
	"fmt"
	"sync/atomic"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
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
	waiter         fastWaiter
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
	if sc == nil {
		return
	}
	if !sc.sleeping {
		sc.sleeping = true
		sc.as.decAwakeContexts()
	}
	// Task is about to block in Sentry; release any affine executor thread
	// immediately so it returns to DispatchQueue (where a single spinner waits
	// for peer tasks and extra threads sleep cleanly) instead of pinning a core
	// on a blocked slot.
	raw := sc.raw
	cur := atomic.LoadUint32(&raw.Doorbell)
	switch cur &^ hosted.DoorbellWaitBit {
	case hosted.DoorbellDoneSyscallAffine:
		atomic.CompareAndSwapUint32(&raw.Doorbell, cur, hosted.DoorbellDetachingSyscall)
	case hosted.DoorbellDoneFaultAffine:
		atomic.CompareAndSwapUint32(&raw.Doorbell, cur, hosted.DoorbellDetachingFault)
	}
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
	regs := &ac.StateData().Regs.PtraceRegs
	tls := uint64(ac.TLS())
	sample := (c.sampleCounter & sampleMask) == 0
	c.sampleCounter++
	flags := uint32(0)
	if sample {
		flags |= hosted.FlagSampleTicks
	}
	if c.needRestoreFPState {
		flags |= hosted.FlagFPDirty
	}

	wroteFull := false
	for {
		state := atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
		if state == hosted.DoorbellUnexpectedDeath || as.dead.Load() {
			return 0, errDeadSubprocess
		}
		if state == hosted.DoorbellDetachingSyscall || state == hosted.DoorbellDetachingFault {
			if err := as.waitDetaching(raw); err != nil {
				return 0, err
			}
			continue
		}

		// Fast affine return: only x0 changed since the previous syscall on the same affine thread.
		if !wroteFull && state == hosted.DoorbellDoneSyscallAffine && c.canAffineRet(regs, tls) {
			raw.RetVal = regs.Regs[0]
			raw.Flags = flags
			sc.startWaitingTS = sampleStartTS(sample)
			if atomic.CompareAndSwapUint32(&raw.Doorbell, hosted.DoorbellDoneSyscallAffine, hosted.DoorbellRunAffineRet) {
				return hosted.DoorbellRunAffineRet, nil
			}
			continue
		}

		if !wroteFull {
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
			wroteFull = true
		}

		if state == hosted.DoorbellDoneSyscallAffine || state == hosted.DoorbellDoneFaultAffine {
			if atomic.CompareAndSwapUint32(&raw.Doorbell, state, hosted.DoorbellRunAffineFull) {
				return hosted.DoorbellRunAffineFull, nil
			}
			continue
		}

		atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellRunQueued)
		if err := as.queue.push(sc.cid, &as.dead, &as.liveThreads, &as.awakeContexts); err != nil {
			return 0, err
		}
		return hosted.DoorbellRunQueued, nil
	}
}

func (c *Context) canAffineRet(regs *linux.PtraceRegs, tls uint64) bool {
	if !c.lastWasSyscall || c.needRestoreFPState || tls != c.lastTLS {
		return false
	}
	if regs.Pc != c.lastRegs.Pc || regs.Sp != c.lastRegs.Sp || regs.Pstate != c.lastRegs.Pstate {
		return false
	}
	for i := 1; i < len(regs.Regs); i++ {
		if regs.Regs[i] != c.lastRegs.Regs[i] {
			return false
		}
	}
	return true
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
	if !p.disableFastPath {
		for {
			if p.tryAcquireSpinner() {
				completed, err := c.spinWait(as, sc, cmd)
				p.releaseSpinner()
				if err != nil {
					return err
				}
				slowPath = !completed
				break
			}
			completed, retry, err := c.waitViaSpinner(as, sc, cmd)
			if err != nil {
				return err
			}
			if completed {
				slowPath = false
				break
			}
			if !retry {
				break
			}
		}
	}
	if slowPath {
		if cmd == hosted.DoorbellRunQueued && !sc.isAcked() {
			as.ensureExecThread()
		}
		if err := c.sleepOnDoorbell(as, sc, cmd); err != nil {
			return err
		}
	}
	c.recordSpinSample(sc, slowPath)
	return nil
}

// waitViaSpinner registers this Context onto the active spinner's userspace
// poll set instead of immediately falling into kernel FUTEX_WAIT/FUTEX_WAKE.
func (c *Context) waitViaSpinner(as *AddressSpace, sc *contextSlot, cmd uint32) (completed, retry bool, err error) {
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
	p := c.platform
	idx := p.waiters.add(w)
	if idx < 0 {
		return false, false, nil
	}
	// StoreLoad pair with releaseSpinner(): if all spinners exited right as we
	// registered, reclaim our slot and retry acquiring the spinner token.
	if p.spinActive.Load() == 0 && p.waiters.removeIfPresent(idx, w) {
		return false, true, nil
	}
	<-w.ch
	done := atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd
	dead := as.dead.Load()
	if done || dead {
		// If we received a spinner handoff baton (spinActive==0) and do not
		// become the next spinner ourselves, forward the baton to another waiter.
		if p.spinActive.Load() == 0 && p.waiters.hasWaiters() {
			p.waiters.handoffOne()
		}
		if done {
			return true, false, nil
		}
		return false, false, errDeadSubprocess
	}
	if w.timedOut.Load() {
		if p.spinActive.Load() == 0 && p.waiters.hasWaiters() {
			p.waiters.handoffOne()
		}
		return false, false, nil
	}
	// Woken by spinner handoff while still pending: retry acquiring spinner.
	return false, true, nil
}

func (c *Context) spinWait(as *AddressSpace, sc *contextSlot, cmd uint32) (bool, error) {
	raw := sc.raw
	p := c.platform
	waiterProgressed := false
	// First batch runs with zero ISB+cntvct overhead; fast syscalls finish here.
	for i := range spinSampleBatch {
		if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return true, nil
		}
		if (i&7) == 7 && p.waiters.hasWaiters() && p.waiters.poll() {
			waiterProgressed = true
		}
		spinloop()
	}
	if as.dead.Load() {
		return false, errDeadSubprocess
	}

	spinStart := sc.startWaitingTS
	if spinStart == 0 {
		spinStart = uint64(cputicks())
	}
	limit := 2 * p.spin.timeout()
	kicked := cmd != hosted.DoorbellRunQueued

	for {
		for i := range spinSampleBatch {
			if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
				return true, nil
			}
			if (i&7) == 7 && p.waiters.hasWaiters() && p.waiters.poll() {
				waiterProgressed = true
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
			if !waiterProgressed {
				p.waiters.wakeAllTimedOut()
			}
			return false, nil
		}
	}
}

func (c *Context) sleepOnDoorbell(as *AddressSpace, sc *contextSlot, cmd uint32) error {
	err := c.sleepOnDoorbellWithTimeout(as, sc, cmd, stuckContextTimeout, contextCheckupTimeout, as.alive)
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

func (*Context) sleepOnDoorbellWithTimeout(as *AddressSpace, sc *contextSlot, cmd uint32, stuckTimeout, checkupTimeout time.Duration, alive func() bool) error {
	raw := sc.raw
	sleep := contextPreemptTimeout
	timeout := unix.NsecToTimespec(sleep.Nanoseconds())
	interruptsSent := 0
	var now, deadline time.Time

	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		if cur&^hosted.DoorbellWaitBit != cmd {
			return nil
		}
		if as.dead.Load() {
			return errDeadSubprocess
		}
		waitVal := cmd | hosted.DoorbellWaitBit
		if cur&hosted.DoorbellWaitBit == 0 {
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cmd, waitVal) {
				continue
			}
		}
		if as.dead.Load() {
			return errDeadSubprocess
		}

		errno := futexWait(&raw.Doorbell, waitVal, &timeout)
		if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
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
		if !alive() {
			return errDeadSubprocess
		}
		acked := sc.isAcked()
		if (interruptsSent > 0 || !acked) && now.After(deadline) {
			if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
				return nil
			}
			return errStuckContext
		}
		if !acked {
			as.ensureExecThread()
			continue
		}
		if as.queue.isEmpty() {
			// Keep polling at contextPreemptTimeout so newly woken contexts are
			// preempted within one quantum rather than waiting up to checkupTimeout.
			// While uncontended and un-interrupted, slide the stuck deadline forward
			// so long CPU-bound guest runs do not trip stuckTimeout.
			if interruptsSent == 0 {
				deadline = now.Add(stuckTimeout)
			}
			continue
		}
		if err := sc.interrupt(); err != nil {
			if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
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
	state := atomic.LoadUint32(&raw.Doorbell) &^ hosted.DoorbellWaitBit
	if state == hosted.DoorbellUnexpectedDeath {
		return false, hostarch.NoAccess, errDeadSubprocessContext
	}

	regs := &ac.StateData().Regs
	regs.PtraceRegs = raw.Regs
	if !ac.SetTLS(uintptr(raw.TLS)) {
		panic(fmt.Sprintf("asl: ac.SetTLS(%#x) failed", raw.TLS))
	}
	c.needToPullFullState = true

	switch state {
	case hosted.DoorbellDoneSyscallAffine, hosted.DoorbellDetachingSyscall, hosted.DoorbellDoneSyscallDetached:
		c.lastRegs = regs.PtraceRegs
		c.lastTLS = raw.TLS
		c.lastWasSyscall = true
		return true, hostarch.NoAccess, nil
	case hosted.DoorbellDoneFaultAffine, hosted.DoorbellDetachingFault, hosted.DoorbellDoneFaultDetached:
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
