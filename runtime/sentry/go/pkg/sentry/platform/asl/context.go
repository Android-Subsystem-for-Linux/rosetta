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
	spinMisses     uint8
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
	c.spinMisses = 0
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
	c.spinMisses = 0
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

func (c *Context) sleepOnDoorbell(as *AddressSpace, sc *contextSlot, cmd uint32) (bool, error) {
	slept, err := c.sleepOnDoorbellWithTimeout(as, sc, cmd, stuckContextTimeout, contextCheckupTimeout, as.alive)
	if errors.Is(err, errStuckContext) {
		log.TracebackAll(fmt.Sprintf("asl context cid=%d is stuck; killing executor", sc.cid))
		as.kill()
		return slept, errDeadSubprocess
	}
	if errors.Is(err, unix.ESRCH) {
		log.Warningf("asl executor thread disappeared on cid=%d; killing executor", sc.cid)
		as.kill()
		return slept, errDeadSubprocess
	}
	return slept, err
}

type doorbellWatchdog struct {
	sleep          time.Duration
	timeout        unix.Timespec
	stuckTimeout   time.Duration
	checkupTimeout time.Duration
	interruptsSent int
	now            time.Time
	deadline       time.Time
}

func (w *doorbellWatchdog) advanceClock() {
	prev := w.now
	w.now = time.Now()
	if prev.IsZero() {
		w.deadline = w.now.Add(w.stuckTimeout)
		return
	}
	if stall := w.now.Sub(prev) - w.sleep; stall > hostStallThreshold {
		w.deadline = w.deadline.Add(stall)
		if checkupDeadline := w.now.Add(w.checkupTimeout); checkupDeadline.After(w.deadline) {
			w.deadline = checkupDeadline
		}
	}
}

func (w *doorbellWatchdog) onTimeout(as *AddressSpace, sc *contextSlot, cmd uint32, alive func() bool) (done bool, err error) {
	if !alive() {
		return false, errDeadSubprocess
	}
	acked := sc.isAcked()
	if (w.interruptsSent > 0 || !acked) && w.now.After(w.deadline) {
		if atomic.LoadUint32(&sc.raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return true, nil
		}
		return false, errStuckContext
	}
	if !acked {
		as.ensureExecThread()
		return false, nil
	}
	if as.queue.isEmpty() {
		// Keep polling at contextPreemptTimeout so newly woken contexts are
		// preempted within one quantum rather than waiting up to checkupTimeout.
		// While uncontended and un-interrupted, slide the stuck deadline forward
		// so long CPU-bound guest runs do not trip stuckTimeout.
		if w.interruptsSent == 0 {
			w.deadline = w.now.Add(w.stuckTimeout)
		}
		return false, nil
	}
	if err := sc.interrupt(); err != nil {
		if atomic.LoadUint32(&sc.raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return true, nil
		}
		return false, err
	}
	if w.interruptsSent == 0 {
		if checkupDeadline := w.now.Add(w.checkupTimeout); checkupDeadline.After(w.deadline) {
			w.deadline = checkupDeadline
		}
		w.sleep = w.checkupTimeout
		w.timeout = unix.NsecToTimespec(w.sleep.Nanoseconds())
	}
	w.interruptsSent++
	return false, nil
}

func (*Context) sleepOnDoorbellWithTimeout(as *AddressSpace, sc *contextSlot, cmd uint32, stuckTimeout, checkupTimeout time.Duration, alive func() bool) (bool, error) {
	raw := sc.raw
	wd := doorbellWatchdog{
		sleep:          contextPreemptTimeout,
		timeout:        unix.NsecToTimespec(contextPreemptTimeout.Nanoseconds()),
		stuckTimeout:   stuckTimeout,
		checkupTimeout: checkupTimeout,
	}
	slept := false

	for {
		cur := atomic.LoadUint32(&raw.Doorbell)
		if cur&^hosted.DoorbellWaitBit != cmd {
			return slept, nil
		}
		if as.dead.Load() {
			return slept, errDeadSubprocess
		}
		waitVal := cmd | hosted.DoorbellWaitBit
		if cur&hosted.DoorbellWaitBit == 0 {
			if !atomic.CompareAndSwapUint32(&raw.Doorbell, cmd, waitVal) {
				continue
			}
		}
		slept = true
		if as.dead.Load() {
			return slept, errDeadSubprocess
		}

		errno := futexWait(&raw.Doorbell, waitVal, &wd.timeout)
		if atomic.LoadUint32(&raw.Doorbell)&^hosted.DoorbellWaitBit != cmd {
			return slept, nil
		}
		if errno != 0 && errno != unix.ETIMEDOUT {
			return slept, fmt.Errorf("asl doorbell futex wait: %w", errno)
		}
		wd.advanceClock()
		if errno == 0 {
			continue
		}
		done, err := wd.onTimeout(as, sc, cmd, alive)
		if err != nil || done {
			return slept, err
		}
	}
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
