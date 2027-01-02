//go:build arm64

package asl

import (
	"errors"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
)

func TestAdaptiveSpinBimodalAndCompetitiveBounds(t *testing.T) {
	var s adaptiveSpin
	s.init(400) // minLimit=100 (5 us), maxLimit=800 (40 us)

	// Non-sampled slow-path round: waited == 0 updates wake (clamped to maxLimit), never wait.
	s.record(0, 2000)
	if s.wait.Load() != 0 {
		t.Fatalf("wait EMA mutated on waited==0: got %d", s.wait.Load())
	}
	if got := s.wake.Load(); got <= 400 || got > 800 {
		t.Fatalf("wake EMA = %d, want in (400, 800]", got)
	}

	// Catchable medium waits (<= ceiling) raise limit up to 2*base (maxLimit).
	for range 24 {
		s.record(350, 0)
	}
	if got := s.timeout(); got <= 400 || got > 800 {
		t.Fatalf("catchable medium limit = %d, want in (400, 800]", got)
	}

	// Bimodal mix (80% fast 30-tick bursts + 20% 40,000-tick compute runs) must
	// NOT inflate limit into the empty valley between modes.
	for range 40 {
		s.record(30, 0)
		s.record(30, 0)
		s.record(30, 0)
		s.record(30, 0)
		s.record(40_000, 500)
	}
	if got := s.timeout(); got != 100 {
		t.Fatalf("bimodal limit = %d, want minLimit=100", got)
	}

	// Pure long uncatchable runs decay limit to minLimit and respect [base/4, 2*base].
	for range 32 {
		s.record(10_000, 5_000)
	}
	if got := s.timeout(); got != 100 {
		t.Fatalf("long-run limit = %d, want minLimit=100", got)
	}
}

func TestFastWaiterSetDeadlinesPollAndHandoff(t *testing.T) {
	var set fastWaiterSet
	as := &AddressSpace{}
	var s1, s2, s3, s4 hosted.ContextSlot
	for _, s := range []*hosted.ContextSlot{&s1, &s2, &s3, &s4} {
		atomic.StoreUint32(&s.Doorbell, hosted.DoorbellRunQueued)
	}

	w1 := &fastWaiter{as: as, slot: &s1, cmd: hosted.DoorbellRunQueued, deadline: 200, ch: make(chan struct{}, 1)}
	w2 := &fastWaiter{as: as, slot: &s2, cmd: hosted.DoorbellRunQueued, deadline: 500, ch: make(chan struct{}, 1)}
	w3 := &fastWaiter{as: as, slot: &s3, cmd: hosted.DoorbellRunQueued, deadline: 1000, ch: make(chan struct{}, 1)}

	if set.add(w1) < 0 || set.add(w2) < 0 || set.add(w3) < 0 {
		t.Fatal("failed to register waiters")
	}
	// poll(0) skips deadline checks and leaves all pending waiters registered.
	set.poll(0)
	if !set.hasWaiters() {
		t.Fatal("poll(0) unexpectedly drained pending waiters")
	}
	for name, w := range map[string]*fastWaiter{"w1": w1, "w2": w2, "w3": w3} {
		select {
		case <-w.ch:
			t.Fatalf("%s unexpectedly woken while pending", name)
		default:
		}
	}

	// Completing s1 wakes w1 as waiterCompleted; peer progress must NOT suppress w2's expiry.
	atomic.StoreUint32(&s1.Doorbell, hosted.DoorbellDoneSyscallDetached)
	set.poll(600)
	assertWaiterOutcome(t, "w1", w1, waiterCompleted)
	assertWaiterOutcome(t, "w2", w2, waiterTimedOut)

	// w3 (deadline 1000) remains registered and receives handoff at now=700.
	set.handoffOne(700)
	assertWaiterOutcome(t, "w3", w3, waiterHandoff)
	if set.hasWaiters() {
		t.Fatal("waiter set not empty after handoffOne")
	}

	// An already-expired waiter must be evicted as waiterTimedOut (never handed off).
	w4 := &fastWaiter{as: as, slot: &s4, cmd: hosted.DoorbellRunQueued, deadline: 650, ch: make(chan struct{}, 1)}
	if set.add(w4) < 0 {
		t.Fatal("failed to register w4")
	}
	set.handoffOne(700)
	assertWaiterOutcome(t, "w4", w4, waiterTimedOut)
	if set.hasWaiters() {
		t.Fatal("waiter set not empty after expired handoffOne")
	}
}

func assertWaiterOutcome(t *testing.T, name string, w *fastWaiter, want uint32) {
	t.Helper()
	select {
	case <-w.ch:
		if got := w.outcome.Load(); got != want {
			t.Fatalf("%s outcome = %d, want %d", name, got, want)
		}
	default:
		t.Fatalf("%s was not woken", name)
	}
}

func TestSingleSpinnerBudgetAndHandoff(t *testing.T) {
	p := &Platform{spinBudget: 1}
	if !p.tryAcquireSpinner() {
		t.Fatal("first tryAcquireSpinner failed")
	}
	if p.tryAcquireSpinner() {
		t.Fatal("second concurrent tryAcquireSpinner succeeded with spinBudget=1")
	}

	as := &AddressSpace{}
	var slot hosted.ContextSlot
	atomic.StoreUint32(&slot.Doorbell, hosted.DoorbellRunQueued)
	w := &fastWaiter{
		as:       as,
		slot:     &slot,
		cmd:      hosted.DoorbellRunQueued,
		deadline: uint64(cputicks()) + 1_000_000_000,
		ch:       make(chan struct{}, 1),
	}
	if p.waiters.add(w) < 0 {
		t.Fatal("failed to add waiter")
	}

	p.releaseSpinner()
	assertWaiterOutcome(t, "handoff waiter", w, waiterHandoff)
	if !p.tryAcquireSpinner() {
		t.Fatal("tryAcquireSpinner failed after releaseSpinner")
	}
	p.releaseSpinner()
}

func TestContextDirectSleepBackoffAndRecovery(t *testing.T) {
	p := &Platform{spinBudget: 1}
	p.spin.init(400)

	var rawQ hosted.DispatchQueue
	var q dispatchQueue
	q.init(&rawQ, false)
	slots := make([]hosted.ContextSlot, 2)
	as := &AddressSpace{
		platform: p,
		queue:    q,
		slots:    slots,
	}
	as.initRefs()
	as.liveThreads.Store(1)

	sc := &contextSlot{as: as, raw: &slots[0], cid: 0}
	c := &Context{platform: p}
	c.slot.Store(sc)

	// Stale DoneTicks when slept==false must not pollute wake EMA and keeps spinMisses=0.
	atomic.StoreUint64(&sc.raw.DoneTicks, 1)
	wakeBefore := p.spin.wake.Load()
	c.recordWaitOutcome(sc, true, false, 100)
	if p.spin.wake.Load() != wakeBefore || c.spinMisses != 0 {
		t.Fatalf("slept=false polluted wake=%d (want %d) or spinMisses=%d", p.spin.wake.Load(), wakeBefore, c.spinMisses)
	}

	// Two consecutive slow sleeps trigger direct-sleep mode (spinMisses == spinMissThreshold).
	now := uint64(cputicks())
	atomic.StoreUint64(&sc.raw.DoneTicks, now)
	c.recordWaitOutcome(sc, true, true, now-20_000)
	if c.spinMisses != 1 {
		t.Fatalf("after 1 slow sleep spinMisses = %d, want 1", c.spinMisses)
	}
	c.recordWaitOutcome(sc, true, true, now-20_000)
	if c.spinMisses != spinMissThreshold {
		t.Fatalf("after 2 slow sleeps spinMisses = %d, want %d", c.spinMisses, spinMissThreshold)
	}

	// In direct-sleep mode with the single spinner busy, waitForCompletion bypasses
	// fastWaiterSet and goes straight to sleepOnDoorbell; a fast return resets spinMisses.
	p.spinActive.Store(1)
	defer p.spinActive.Store(0)
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, 0)
	var sawWaiter atomic.Bool
	go func() {
		for atomic.LoadUint32(&sc.raw.Doorbell)&hosted.DoorbellWaitBit == 0 {
			time.Sleep(time.Millisecond)
		}
		if p.waiters.hasWaiters() {
			sawWaiter.Store(true)
		}
		atomic.StoreUint64(&sc.raw.DoneTicks, uint64(cputicks()))
		atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneSyscallDetached)
		futexWake(&sc.raw.Doorbell, 1)
	}()
	if err := c.waitForCompletion(as, sc, hosted.DoorbellRunQueued); err != nil {
		t.Fatalf("direct-sleep waitForCompletion failed: %v", err)
	}
	if sawWaiter.Load() || p.waiters.hasWaiters() {
		t.Fatal("direct-sleep Context unexpectedly registered in fastWaiterSet")
	}

	// A fast sampled slow-path return (waited <= timeout) immediately re-enables spinning.
	now = uint64(cputicks())
	atomic.StoreUint64(&sc.raw.DoneTicks, now)
	c.recordWaitOutcome(sc, true, true, now-10)
	if c.spinMisses != 0 {
		t.Fatalf("fast return did not reset spinMisses: got %d", c.spinMisses)
	}

	// Release also resets spinMisses.
	c.spinMisses = spinMissThreshold
	c.Release()
	if c.spinMisses != 0 {
		t.Fatalf("Release did not reset spinMisses: got %d", c.spinMisses)
	}
}

func TestPrepareSleepDetachesAffineSlot(t *testing.T) {
	as := &AddressSpace{slots: make([]hosted.ContextSlot, 2)}
	as.initRefs()
	as.awakeContexts.Store(1)

	sc := &contextSlot{as: as, raw: &as.slots[0], cid: 0, sleeping: false}
	c := &Context{}
	c.slot.Store(sc)

	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneSyscallAffine)
	c.PrepareSleep()
	if !sc.sleeping || as.awakeContexts.Load() != 0 {
		t.Fatalf("PrepareSleep sleeping=%v awake=%d, want true/0", sc.sleeping, as.awakeContexts.Load())
	}
	if got := atomic.LoadUint32(&sc.raw.Doorbell); got != hosted.DoorbellDetachingSyscall {
		t.Fatalf("Doorbell = %d, want DoorbellDetachingSyscall", got)
	}

	// Second call while already sleeping still detaches fault affine safely without underflowing awakeContexts.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneFaultAffine)
	c.PrepareSleep()
	if as.awakeContexts.Load() != 0 {
		t.Fatalf("awakeContexts underflowed to %d", as.awakeContexts.Load())
	}
	if got := atomic.LoadUint32(&sc.raw.Doorbell); got != hosted.DoorbellDetachingFault {
		t.Fatalf("Doorbell = %d, want DoorbellDetachingFault", got)
	}
}

func TestDispatchQueueWakeGating(t *testing.T) {
	var raw hosted.DispatchQueue
	var q dispatchQueue
	q.init(&raw, true)
	if atomic.LoadUint32(&raw.FastPathDisabled) != 1 {
		t.Fatal("FastPathDisabled not propagated")
	}

	var live atomic.Int32
	var awake atomic.Uint32
	live.Store(2)
	awake.Store(1)

	// 2 live threads, 1 sleeping => 1 active >= 1 awake context => skip wake.
	atomic.StoreUint32(&raw.SleepingThreads, 1)
	if err := q.push(1, nil, &live, &awake); err != nil {
		t.Fatalf("push failed: %v", err)
	}
	if got := atomic.LoadUint32(&raw.WakeSeq); got != 0 {
		t.Fatalf("WakeSeq = %d, want 0 when active(1) >= awake(1)", got)
	}

	// 2 awake contexts > 1 active => wake sleeper.
	awake.Store(2)
	if err := q.push(2, nil, &live, &awake); err != nil {
		t.Fatalf("push failed: %v", err)
	}
	if got := atomic.LoadUint32(&raw.WakeSeq); got != 1 {
		t.Fatalf("WakeSeq = %d, want 1 when active(1) < awake(2)", got)
	}

	// All threads sleeping (active == 0) => must wake even for 1 awake context.
	awake.Store(1)
	atomic.StoreUint32(&raw.SleepingThreads, 2)
	if err := q.push(3, nil, &live, &awake); err != nil {
		t.Fatalf("push failed: %v", err)
	}
	if got := atomic.LoadUint32(&raw.WakeSeq); got != 2 {
		t.Fatalf("WakeSeq = %d, want 2 when active == 0", got)
	}
}

func TestSleepOnDoorbellUnackedStuckTimeoutAndEmptyQueueQuantum(t *testing.T) {
	var rawQ hosted.DispatchQueue
	var q dispatchQueue
	q.init(&rawQ, false)
	slots := make([]hosted.ContextSlot, 2)
	as := &AddressSpace{
		platform: &Platform{nativeThreads: 1},
		queue:    q,
		slots:    slots,
	}
	as.liveThreads.Store(1)

	alwaysAlive := func() bool { return true }
	sc := &contextSlot{as: as, raw: &slots[0], cid: 0}
	c := &Context{}

	// 0. Already-completed doorbell returns slept=false without publishing WaitBit.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneSyscallDetached)
	slept, err := c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Millisecond, 5*time.Second, alwaysAlive)
	if err != nil || slept {
		t.Fatalf("already-done sleepOnDoorbell = (slept=%v, err=%v), want (false, nil)", slept, err)
	}

	// 1. An unacked context stuck in the queue must trip errStuckContext after stuckTimeout.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, hosted.InvalidThreadID)
	slept, err = c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Millisecond, 5*time.Second, alwaysAlive)
	if !slept || !errors.Is(err, errStuckContext) {
		t.Fatalf("unacked sleepOnDoorbell = (slept=%v, err=%v), want (true, errStuckContext)", slept, err)
	}

	// 2. An acked uncontended CPU-bound guest running past stuckTimeout must NOT trip errStuckContext.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, 0)
	go func() {
		time.Sleep(60 * time.Millisecond)
		atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneSyscallDetached)
		futexWake(&sc.raw.Doorbell, 1)
	}()
	slept, err = c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Millisecond, 5*time.Second, alwaysAlive)
	if !slept || err != nil {
		t.Fatalf("uncontended acked sleepOnDoorbell = (slept=%v, err=%v), want (true, nil)", slept, err)
	}

	// 3. When the queue starts empty, sleep must NOT back off to checkupTimeout (5s):
	// a newly enqueued contender must trigger interrupt/return well under 5s.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, 0)
	go func() {
		time.Sleep(25 * time.Millisecond)
		var live atomic.Int32
		live.Store(1)
		var awake atomic.Uint32
		awake.Store(2)
		_ = as.queue.push(1, &as.dead, &live, &awake)
	}()
	start := time.Now()
	slept, err = c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Second, 5*time.Second, alwaysAlive)
	elapsed := time.Since(start)
	if !slept || !errors.Is(err, unix.ESRCH) {
		t.Fatalf("contended sleepOnDoorbell = (slept=%v, err=%v), want (true, ESRCH)", slept, err)
	}
	if elapsed > 500*time.Millisecond {
		t.Fatalf("contended wake took %v (backed off to checkupTimeout), want < 500ms", elapsed)
	}
}

func TestSlotReleaseDetachingAndMarkDeadHighWater(t *testing.T) {
	slots := make([]hosted.ContextSlot, 16)
	as := &AddressSpace{
		slots: slots,
	}
	as.initRefs()

	sc0, err := as.allocSlot()
	if err != nil || sc0.cid != 0 {
		t.Fatalf("allocSlot 0 = (%v, %v)", sc0, err)
	}
	sc1, err := as.allocSlot()
	if err != nil || sc1.cid != 1 {
		t.Fatalf("allocSlot 1 = (%v, %v)", sc1, err)
	}

	// Case 1: Executor already initiated DETACHING_SYSCALL before releaseSlot.
	atomic.StoreUint32(&sc0.raw.Doorbell, hosted.DoorbellDetachingSyscall)
	as.releaseSlot(sc0)
	as.slotMu.Lock()
	if len(as.slotFree) != 0 || len(as.draining) != 1 || as.draining[0] != 0 {
		as.slotMu.Unlock()
		t.Fatalf("DETACHING slot must enter draining, got free=%v draining=%v", as.slotFree, as.draining)
	}
	as.slotMu.Unlock()

	// Case 2: Executor finishes detach -> next allocSlot reaps cid=0 cleanly.
	atomic.StoreUint32(&slots[0].Doorbell, hosted.DoorbellDoneSyscallDetached)
	scReused, err := as.allocSlot()
	if err != nil || scReused.cid != 0 {
		t.Fatalf("expected reaped cid=0, got (%v, %v)", scReused, err)
	}

	// Case 3: releaseSlot on DONE_FAULT_AFFINE transitions to DETACHING_FAULT and parks in draining.
	atomic.StoreUint32(&sc1.raw.Doorbell, hosted.DoorbellDoneFaultAffine)
	as.releaseSlot(sc1)
	if got := atomic.LoadUint32(&slots[1].Doorbell); got != hosted.DoorbellDetachingFault {
		t.Fatalf("slot 1 doorbell = %d, want DETACHING_FAULT", got)
	}

	// Case 4: markDead only touches 0..allocatedSlots (2), leaving slots[2..] untouched.
	as.markDead()
	for i := range 2 {
		if got := atomic.LoadUint32(&slots[i].Doorbell); got != hosted.DoorbellUnexpectedDeath {
			t.Fatalf("slot %d doorbell = %d, want UNEXPECTED_DEATH", i, got)
		}
	}
	if got := atomic.LoadUint32(&slots[2].Doorbell); got != hosted.DoorbellIdle {
		t.Fatalf("unallocated slot 2 was mutated to %d", got)
	}
	as.releaseSlot(scReused)
}
