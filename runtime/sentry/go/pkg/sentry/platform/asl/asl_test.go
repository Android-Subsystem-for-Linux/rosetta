//go:build arm64

package asl

import (
	"errors"
	"runtime"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

func TestDispatchQueuePushWrapAndFull(t *testing.T) {
	var raw hosted.DispatchQueue
	var q dispatchQueue
	q.init(&raw, false)
	if !q.isEmpty() {
		t.Fatal("fresh dispatch queue must be empty")
	}

	var live atomic.Int32
	var awake atomic.Uint32
	awake.Store(1)

	// Push across uint32 wrap-around boundary while consuming and releasing slots.
	for i := range uint32(hosted.MaxContextSlots * 6) {
		cid := i % hosted.MaxContexts
		if err := q.push(cid, nil, &live, &awake); err != nil {
			t.Fatalf("push %d failed: %v", i, err)
		}
		head := atomic.LoadUint32(&raw.Head)
		tail := atomic.LoadUint32(&raw.Tail)
		if tail-head != 1 {
			t.Fatalf("iter %d: tail-head = %d, want 1", i, tail-head)
		}
		entry := atomic.LoadUint64(&raw.Ring[head%hosted.MaxContextSlots])
		want := (uint64(head) << hosted.RingIndexShift) | uint64(cid)
		if entry != want {
			t.Fatalf("iter %d: ring entry = %#x, want %#x", i, entry, want)
		}
		nextTicket := head + hosted.MaxContextSlots
		atomic.StoreUint64(
			&raw.Ring[head%hosted.MaxContextSlots],
			(uint64(nextTicket)<<hosted.RingIndexShift)|uint64(hosted.InvalidContextID),
		)
		atomic.StoreUint32(&raw.Head, head+1)
	}
	if !q.isEmpty() {
		t.Fatal("queue must be empty after draining all entries")
	}

	// Filling all MaxContextSlots-1 entries succeeds; the next detects overflow.
	for i := range hosted.MaxContexts {
		if err := q.push(i, nil, &live, &awake); err != nil {
			t.Fatalf("fill push %d failed: %v", i, err)
		}
	}
	err := q.push(0, nil, &live, &awake)
	if err == nil || err.Errno != unix.EPERM {
		t.Fatalf("full push error = %v, want EPERM", err)
	}
}

func TestDispatchQueueConcurrentProducersAndConsumers(t *testing.T) {
	var raw hosted.DispatchQueue
	var q dispatchQueue
	q.init(&raw, false)

	// Each context slot has at most one in-flight push at a time (matching
	// Context.Switch's Doorbell lifecycle). With 64 concurrent contexts and 8
	// consumers, Head constantly catches up to Tail (exercising head == next)
	// across uint32 wrap-around and multiple 4096-slot ring laps.
	const (
		contexts  = 64
		consumers = 8
		rounds    = 1024 // 65536 total pushes: 16 full ring laps across uint32 wrap
		total     = contexts * rounds
	)
	var ready [contexts]atomic.Uint32 // 1 = queued/in-flight, 0 = completed
	var consumed atomic.Uint64
	var prodErr atomic.Pointer[platform.ContextError]
	var dead atomic.Bool

	var cwg sync.WaitGroup
	for range consumers {
		cwg.Add(1)
		go func() {
			defer cwg.Done()
			for {
				if consumed.Load() >= total || dead.Load() {
					return
				}
				head := atomic.LoadUint32(&raw.Head)
				tail := atomic.LoadUint32(&raw.Tail)
				if head == tail {
					runtime.Gosched()
					continue
				}
				if !atomic.CompareAndSwapUint32(&raw.Head, head, head+1) {
					continue
				}
				slot := &raw.Ring[head%hosted.MaxContextSlots]
				for {
					entry := atomic.LoadUint64(slot)
					cid := uint32(entry)
					if uint32(entry>>hosted.RingIndexShift) == head && cid != hosted.InvalidContextID {
						nextTicket := head + hosted.MaxContextSlots
						atomic.StoreUint64(slot, (uint64(nextTicket)<<hosted.RingIndexShift)|uint64(hosted.InvalidContextID))
						ready[cid].Store(0)
						consumed.Add(1)
						break
					}
					if dead.Load() {
						return
					}
					runtime.Gosched()
				}
			}
		}()
	}

	var liveThreads atomic.Int32
	liveThreads.Store(consumers)
	var awakeContexts atomic.Uint32
	awakeContexts.Store(contexts)

	var pwg sync.WaitGroup
	for cid := range uint32(contexts) {
		pwg.Add(1)
		go func(id uint32) {
			defer pwg.Done()
			for range rounds {
				ready[id].Store(1)
				if err := q.push(id, &dead, &liveThreads, &awakeContexts); err != nil {
					prodErr.CompareAndSwap(nil, err)
					dead.Store(true)
					return
				}
				for ready[id].Load() != 0 {
					if dead.Load() {
						return
					}
					runtime.Gosched()
				}
			}
		}(cid)
	}
	pwg.Wait()
	cwg.Wait()
	if err := prodErr.Load(); err != nil {
		t.Fatalf("concurrent push failed: %v", err)
	}
	if got := consumed.Load(); got != total {
		t.Fatalf("consumed = %d, want %d", got, total)
	}
	if !q.isEmpty() {
		t.Fatal("queue not empty after concurrent stress")
	}
}

func TestMappingChannelRoundTripAndMarkDead(t *testing.T) {
	var req hosted.MappingRequest
	var reply hosted.MappingReply
	var ch mappingChannel
	ch.init(&req, &reply)
	var dead atomic.Bool

	// Simulate executor replying across a normal sequence and across 30-bit wrap.
	ch.seq = hosted.MappingSeqMask - 1
	done := make(chan error, 1)
	go func() {
		for range 3 {
			var seq uint32
			for {
				seq = atomic.LoadUint32(&req.ReqSeq)
				if seq != 0 && seq != (atomic.LoadUint32(&reply.AckSeq)&hosted.MappingSeqMask) {
					break
				}
				time.Sleep(time.Millisecond)
			}
			reply.Ret = uint64(req.Sysno + 100)
			for {
				cur := atomic.LoadUint32(&reply.AckSeq)
				next := (cur & hosted.MappingDeadBit) | seq
				if atomic.CompareAndSwapUint32(&reply.AckSeq, cur, next) {
					if cur&hosted.MappingSentryWaiting != 0 {
						futexWake(&reply.AckSeq, 1)
					}
					break
				}
			}
		}
		done <- nil
	}()

	for i := range uintptr(3) {
		ret, err := ch.call(&dead, 10+i)
		if err != nil {
			t.Fatalf("call %d failed: %v", i, err)
		}
		if ret != 110+i {
			t.Fatalf("call %d ret = %d, want %d", i, ret, 110+i)
		}
	}
	<-done
	if ch.seq != 2 {
		t.Fatalf("wrapped seq = %d, want 2 (skipping 0)", ch.seq)
	}

	// Verify markDead unblocks a waiter sleeping in MappingChannel.
	errCh := make(chan error, 1)
	go func() {
		_, err := ch.call(&dead, 99)
		errCh <- err
	}()
	time.Sleep(5 * time.Millisecond)
	dead.Store(true)
	ch.markDead()
	if err := <-errCh; err != errDeadSubprocess {
		t.Fatalf("markDead call error = %v, want errDeadSubprocess", err)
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

func TestAdaptiveSpinWakeOnlyDoesNotPolluteWait(t *testing.T) {
	var s adaptiveSpin
	s.init(400)
	// Non-sampled slow-path round: waited == 0, woke == 2000.
	s.record(0, 2000)
	if s.wait.Load() != 0 {
		t.Fatalf("wait EMA mutated on waited==0: got %d", s.wait.Load())
	}
	if s.wake.Load() <= 400 {
		t.Fatalf("wake EMA did not increase: got %d", s.wake.Load())
	}
	// Sampled round updates wait EMA and raises limit when 2*wait <= 8*base.
	for range 16 {
		s.record(1200, 0)
	}
	if s.timeout() <= 400 {
		t.Fatalf("expected adaptive limit > 400, got %d", s.timeout())
	}
	// Large wake/wait spikes stay bounded by 4*base (ceiling 8*base).
	for range 32 {
		s.record(10_000, 5_000)
	}
	if got := s.timeout(); got > 4*400 {
		t.Fatalf("expected adaptive limit capped at %d, got %d", 4*400, got)
	}
}

func TestProcessNameObserverSemantics(t *testing.T) {
	as := &AddressSpace{
		desiredName: idleProcessName,
		nameWake:    make(chan struct{}, 1),
	}
	as.RegisterProcessName(10, "first-process-name-too-long\x00tail")
	if got := as.desiredName; got != "first-process-n" || len(got) != linux.TASK_COMM_LEN-1 {
		t.Fatalf("truncated name = %q (len %d)", got, len(got))
	}
	// CLONE_VM child must not displace the first representative group.
	as.RegisterProcessName(20, "child")
	if as.desiredName != "first-process-n" {
		t.Fatalf("child displaced representative: %q", as.desiredName)
	}
	as.SetProcessName(10, "renamed")
	if as.desiredName != "renamed" {
		t.Fatalf("SetProcessName failed: %q", as.desiredName)
	}
	as.RemoveProcessName(10)
	if as.desiredName != "child" {
		t.Fatalf("RemoveProcessName fallback = %q, want child", as.desiredName)
	}
	as.resetProcessName()
	if as.desiredName != idleProcessName {
		t.Fatalf("resetProcessName = %q, want %q", as.desiredName, idleProcessName)
	}
}

func TestProcessPriorityObserverSemantics(t *testing.T) {
	// Verify guest scheduler + nice -> non-negative demotion mapping.
	demotionCases := []struct {
		scheduler uint
		niceness  int
		want      int
	}{
		{linux.SCHED_IDLE, -20, 19},
		{linux.SCHED_IDLE, 0, 19},
		{linux.SCHED_IDLE, 19, 19},
		{linux.SCHED_BATCH, -10, 5},
		{linux.SCHED_BATCH, 0, 5},
		{linux.SCHED_BATCH, 12, 12},
		{linux.SCHED_BATCH, 25, 19},
		{linux.SCHED_NORMAL, -20, 0},
		{linux.SCHED_NORMAL, 0, 0},
		{linux.SCHED_NORMAL, 7, 7},
		{linux.SCHED_NORMAL, 19, 19},
		{linux.SCHED_NORMAL, 25, 19},
	}
	for _, tc := range demotionCases {
		if got := demotionNice(tc.scheduler, tc.niceness); got != tc.want {
			t.Errorf("demotionNice(%d, %d) = %d, want %d", tc.scheduler, tc.niceness, got, tc.want)
		}
	}

	const baseNice = -2
	as := &AddressSpace{
		platform:     &Platform{threadPriority: baseNice},
		desiredNice:  baseNice,
		priorityWake: make(chan struct{}, 1),
	}
	drainWake := func() bool {
		select {
		case <-as.priorityWake:
			return true
		default:
			return false
		}
	}

	// Negative nice is clamped to 0 demotion; unchanged desiredNice triggers zero wakeups.
	as.RegisterProcessPriority(10, linux.SCHED_NORMAL, -15)
	if as.desiredNice != baseNice || drainWake() {
		t.Fatalf("negative nice should clamp to baseNice=%d without wakeup, got %d", baseNice, as.desiredNice)
	}

	// Duplicate Register for an existing group does not overwrite.
	as.RegisterProcessPriority(10, linux.SCHED_NORMAL, 15)
	if as.desiredNice != baseNice || drainWake() {
		t.Fatalf("duplicate RegisterProcessPriority overwrote group 10: got %d", as.desiredNice)
	}

	// Demoting group 10 updates desiredNice = min(19, baseNice + 15) = 13 and wakes once.
	as.SetProcessPriority(10, linux.SCHED_NORMAL, 15)
	if as.desiredNice != 13 || !drainWake() {
		t.Fatalf("SetProcessPriority(10, SCHED_NORMAL, 15) = %d, want 13 with wakeup", as.desiredNice)
	}
	// Redundant SetProcessPriority with same effective value produces zero wakeups.
	as.SetProcessPriority(10, linux.SCHED_NORMAL, 15)
	if drainWake() {
		t.Fatal("unchanged SetProcessPriority unexpectedly woke priorityWake")
	}

	// Coalesce burst updates into a single buffered wakeup.
	as.SetProcessPriority(10, linux.SCHED_NORMAL, 10)
	as.SetProcessPriority(10, linux.SCHED_NORMAL, 19)
	as.SetProcessPriority(10, linux.SCHED_NORMAL, 18)
	if as.desiredNice != 16 || !drainWake() {
		t.Fatalf("coalesced desiredNice = %d, want 16 with wakeup", as.desiredNice)
	}
	if drainWake() {
		t.Fatal("burst priority updates were not coalesced")
	}

	// Multiple groups sharing an AddressSpace use the minimum demotion (highest priority).
	as.RegisterProcessPriority(20, linux.SCHED_BATCH, 0) // demotion 5
	if as.desiredNice != baseNice+5 || !drainWake() {
		t.Fatalf("multi-group min desiredNice = %d, want %d", as.desiredNice, baseNice+5)
	}
	// A lower-priority child (SCHED_IDLE -> 19) cannot further demote the AddressSpace.
	as.RegisterProcessPriority(30, linux.SCHED_IDLE, 0) // demotion 19
	if as.desiredNice != baseNice+5 || drainWake() {
		t.Fatalf("lower-priority group demoted AddressSpace to %d", as.desiredNice)
	}

	// Removing the highest-priority group falls back to the next minimum (group 10 -> 18).
	as.RemoveProcessPriority(20)
	if as.desiredNice != 16 || !drainWake() {
		t.Fatalf("RemoveProcessPriority(20) fallback = %d, want 16", as.desiredNice)
	}
	// Removing group 10 leaves only group 30 (19 -> min(19, -2+19) = 17).
	as.RemoveProcessPriority(10)
	if as.desiredNice != 17 || !drainWake() {
		t.Fatalf("RemoveProcessPriority(10) fallback = %d, want 17", as.desiredNice)
	}

	// Returning to idle pool resets priorityGroups and restores baseNice.
	as.resetProcessPriority()
	if as.desiredNice != baseNice || len(as.priorityGroups) != 0 || !drainWake() {
		t.Fatalf("resetProcessPriority = (nice=%d, groups=%d), want (%d, 0)", as.desiredNice, len(as.priorityGroups), baseNice)
	}

	// Positive baseNice + demotionNice clamps at maxHostNice (19).
	asHigh := &AddressSpace{
		platform:     &Platform{threadPriority: 10},
		desiredNice:  10,
		priorityWake: make(chan struct{}, 1),
	}
	asHigh.SetProcessPriority(1, linux.SCHED_NORMAL, 15)
	if asHigh.desiredNice != maxHostNice {
		t.Fatalf("clamped desiredNice = %d, want %d", asHigh.desiredNice, maxHostNice)
	}
}

func TestExecutorPoolTargetsAndUsage(t *testing.T) {
	p := newExecutorPool()
	defer p.beginShutdown()

	cases := []struct {
		peak int
		want int
	}{
		{0, 1}, {1, 1}, {2, 1}, {3, 2}, {4, 2}, {7, 4}, {12, 6}, {20, 8},
	}
	for _, tc := range cases {
		p.mu.Lock()
		p.peak = tc.peak
		got := p.idleTargetLocked()
		p.mu.Unlock()
		if got != tc.want {
			t.Errorf("peak=%d idleTarget=%d, want %d", tc.peak, got, tc.want)
		}
	}

	as := &AddressSpace{platform: &Platform{pool: p}}
	as.phase.Store(uint32(executorActive))
	p.registerSession("w1", as)
	usage := p.usage()
	if usage["w1"] != hostedpb.ExecutorPhase_ACTIVE {
		t.Fatalf("usage[w1] = %v, want ACTIVE", usage["w1"])
	}
	p.unregisterSession("w1")
	if _, ok := p.usage()["w1"]; ok {
		t.Fatal("w1 remained after unregister")
	}

	// Verify ContextError wrapping contract for ECHILD / EPERM.
	if ce := toContextError(errDeadSubprocess); ce.Errno != unix.ECHILD {
		t.Fatalf("dead error errno = %v, want ECHILD", ce.Errno)
	}
}

func TestFastWaiterSetPollHandoffAndTimeout(t *testing.T) {
	var set fastWaiterSet
	as := &AddressSpace{}
	var s1, s2, s3 hosted.ContextSlot
	atomic.StoreUint32(&s1.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&s2.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&s3.Doorbell, hosted.DoorbellRunQueued)

	w1 := &fastWaiter{as: as, slot: &s1, cmd: hosted.DoorbellRunQueued, ch: make(chan struct{}, 1)}
	w2 := &fastWaiter{as: as, slot: &s2, cmd: hosted.DoorbellRunQueued, ch: make(chan struct{}, 1)}
	w3 := &fastWaiter{as: as, slot: &s3, cmd: hosted.DoorbellRunQueued, ch: make(chan struct{}, 1)}

	if set.add(w1) < 0 || set.add(w2) < 0 || set.add(w3) < 0 {
		t.Fatal("failed to register waiters")
	}
	if set.poll() {
		t.Fatal("poll reported progress while all slots still pending")
	}

	// Completing s1 wakes only w1 without marking timedOut.
	atomic.StoreUint32(&s1.Doorbell, hosted.DoorbellDoneSyscallDetached)
	if !set.poll() {
		t.Fatal("poll missed completed slot")
	}
	select {
	case <-w1.ch:
		if w1.timedOut.Load() {
			t.Fatal("completed waiter unexpectedly marked timedOut")
		}
	default:
		t.Fatal("w1 was not woken by poll")
	}

	// handoffOne wakes one remaining waiter without timedOut.
	set.handoffOne()
	select {
	case <-w2.ch:
		if w2.timedOut.Load() {
			t.Fatal("handoff waiter unexpectedly marked timedOut")
		}
	default:
		t.Fatal("w2 was not woken by handoffOne")
	}

	// wakeAllTimedOut drains remaining waiter with timedOut=true.
	set.wakeAllTimedOut()
	select {
	case <-w3.ch:
		if !w3.timedOut.Load() {
			t.Fatal("w3 missing timedOut=true")
		}
	default:
		t.Fatal("w3 was not woken by wakeAllTimedOut")
	}
	if set.hasWaiters() {
		t.Fatal("waiter set not empty after wakeAllTimedOut")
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

func TestExecutorPoolSweepIdleWhileActive(t *testing.T) {
	p := newExecutorPool()
	defer p.beginShutdown()

	now := time.Now()
	old1 := &AddressSpace{platform: &Platform{pool: p}, idleAt: now.Add(-idleExecutorTTL - time.Second)}
	old2 := &AddressSpace{platform: &Platform{pool: p}, idleAt: now.Add(-idleExecutorTTL - time.Second)}
	hot := &AddressSpace{platform: &Platform{pool: p}, idleAt: now.Add(-idleExecutorTTL - time.Second)}

	p.mu.Lock()
	p.active = 1
	p.peak = 8
	p.available = []*AddressSpace{old1, old2, hot}
	gen := p.sweepGen
	p.mu.Unlock()

	p.sweepIdle(gen)

	p.mu.Lock()
	if len(p.available) != 1 || p.available[0] != hot {
		p.mu.Unlock()
		t.Fatalf("after 45s sweep with active=1: got %d idle, want only hottest kept", len(p.available))
	}
	if p.peak != 4 {
		p.mu.Unlock()
		t.Fatalf("peak = %d, want 4", p.peak)
	}
	hot.idleAt = now.Add(-2*idleExecutorTTL - time.Second)
	gen = p.sweepGen
	p.mu.Unlock()

	p.sweepIdle(gen)

	p.mu.Lock()
	gotAvail, gotPeak := len(p.available), p.peak
	p.mu.Unlock()
	if gotAvail != 0 || gotPeak != 1 {
		t.Fatalf("after 90s sweep with active=1: avail=%d peak=%d, want 0/1", gotAvail, gotPeak)
	}
}

func TestThreadMaskBitmapReclaimsFailedSlot(t *testing.T) {
	as := &AddressSpace{platform: &Platform{nativeThreads: 4}}
	as.threadMask[0] |= 1 // thread 0 created

	id1, ok := as.allocThreadIDLocked()
	if !ok || id1 != 1 {
		t.Fatalf("first alloc = (%d, %v), want (1, true)", id1, ok)
	}
	id2, ok := as.allocThreadIDLocked()
	if !ok || id2 != 2 {
		t.Fatalf("second alloc = (%d, %v), want (2, true)", id2, ok)
	}
	// Simulate id1 creation failing while id2 succeeded.
	as.threadMask[id1/64] &^= uint64(1) << (id1 % 64)

	retry, ok := as.allocThreadIDLocked()
	if !ok || retry != 1 {
		t.Fatalf("realloc after id1 failure = (%d, %v), want (1, true)", retry, ok)
	}
}

func TestAddressSpaceDeathCallbackRegistration(t *testing.T) {
	p := &Platform{}
	if p.addressSpaceDiedCallback() != nil {
		t.Fatal("fresh platform should have nil death callback")
	}
	var got platform.AddressSpace
	p.SetAddressSpaceDiedCallback(func(as platform.AddressSpace) {
		got = as
	})
	as := &AddressSpace{platform: p}
	cb := p.addressSpaceDiedCallback()
	if cb == nil {
		t.Fatal("death callback not stored")
	}
	cb(as)
	if got != as {
		t.Fatalf("callback got %v, want %v", got, as)
	}
	p.SetAddressSpaceDiedCallback(nil)
	if p.addressSpaceDiedCallback() != nil {
		t.Fatal("death callback was not cleared")
	}
}

func TestExecutorPoolDisposeRetainsMemoryFileOnError(t *testing.T) {
	p := newExecutorPool()
	defer p.beginShutdown()

	// Simulate an AddressSpace whose dispose recorded an unconfirmed Binder death
	// error: pool.dispose must not panic, must mark retainMemoryFile, and must
	// not reclaim shared protocol allocations.
	as := &AddressSpace{
		platform:   &Platform{pool: p},
		disposeErr: errors.New("simulated unconfirmed binder death"),
	}
	as.disposeOnce.Do(func() {})
	p.dispose(as)
	if !p.retainMemoryFile.Load() {
		t.Fatal("retainMemoryFile = false after failed dispose, want true")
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

	// 1. An unacked context stuck in the queue must trip errStuckContext after stuckTimeout.
	sc := &contextSlot{as: as, raw: &slots[0], cid: 0}
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, hosted.InvalidThreadID)
	c := &Context{}
	err := c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Millisecond, 5*time.Second, alwaysAlive)
	if !errors.Is(err, errStuckContext) {
		t.Fatalf("unacked sleepOnDoorbell err = %v, want errStuckContext", err)
	}

	// 2. An acked uncontended CPU-bound guest running past stuckTimeout must NOT trip errStuckContext.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, 0) // acked by thread 0
	go func() {
		time.Sleep(60 * time.Millisecond)
		atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellDoneSyscallDetached)
		futexWake(&sc.raw.Doorbell, 1)
	}()
	if err := c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Millisecond, 5*time.Second, alwaysAlive); err != nil {
		t.Fatalf("uncontended acked sleepOnDoorbell err = %v, want nil", err)
	}

	// 3. When the queue starts empty, sleep must NOT back off to checkupTimeout (5s):
	// a newly enqueued contender must trigger interrupt/return well under 5s.
	atomic.StoreUint32(&sc.raw.Doorbell, hosted.DoorbellRunQueued)
	atomic.StoreUint32(&sc.raw.OwnerTID, 0) // acked by thread 0
	go func() {
		// Let one empty-queue tick pass, then enqueue a second context.
		time.Sleep(25 * time.Millisecond)
		var live atomic.Int32
		live.Store(1)
		var awake atomic.Uint32
		awake.Store(2)
		_ = as.queue.push(1, &as.dead, &live, &awake)
	}()
	start := time.Now()
	err = c.sleepOnDoorbellWithTimeout(as, sc, hosted.DoorbellRunQueued, 30*time.Second, 5*time.Second, alwaysAlive)
	elapsed := time.Since(start)
	// attachment is nil so sc.interrupt() returns unix.ESRCH as soon as the contender is observed.
	if !errors.Is(err, unix.ESRCH) {
		t.Fatalf("contended sleepOnDoorbell err = %v, want ESRCH from interrupt attempt", err)
	}
	if elapsed > 500*time.Millisecond {
		t.Fatalf("contended wake took %v (backed off to checkupTimeout), want < 500ms", elapsed)
	}
}

func TestProtectIfMappedSemantics(t *testing.T) {
	// Verify AddressSpace implements platform.ProtectIfMappedAddressSpace and
	// ignores empty or dead/detached ranges without panicking.
	var as AddressSpace
	var iface platform.ProtectIfMappedAddressSpace = &as
	iface.ProtectIfMapped(hostarch.AddrRange{}, hostarch.Read)
	as.dead.Store(true)
	iface.ProtectIfMapped(hostarch.AddrRange{Start: 0x1000, End: 0x2000}, hostarch.Read)
	as.dead.Store(false)
	// Nil attachment => !alive() => errDeadSubprocess => must not panic.
	iface.ProtectIfMapped(hostarch.AddrRange{Start: 0x1000, End: 0x2000}, hostarch.Read)

	// Verify mappingChannel encodes SYS_MPROTECT arguments cleanly on the wire.
	var req hosted.MappingRequest
	var reply hosted.MappingReply
	var ch mappingChannel
	ch.init(&req, &reply)
	var dead atomic.Bool
	var gotSysno uint64
	var gotArgs [6]uint64
	done := make(chan struct{})
	go func() {
		defer close(done)
		for atomic.LoadUint32(&req.ReqSeq) == 0 {
			time.Sleep(time.Millisecond)
		}
		gotSysno = req.Sysno
		gotArgs = req.Args
		reply.Ret = 0
		atomic.StoreUint32(&reply.AckSeq, atomic.LoadUint32(&req.ReqSeq))
		futexWake(&reply.AckSeq, 1)
	}()

	ar := hostarch.AddrRange{Start: 0x12000, End: 0x15000}
	if _, err := ch.call(
		&dead,
		unix.SYS_MPROTECT,
		arch.SyscallArgument{Value: uintptr(ar.Start)},
		arch.SyscallArgument{Value: uintptr(ar.Length())},
		arch.SyscallArgument{Value: uintptr(hostarch.AccessType{Read: true, Execute: true}.Prot())},
	); err != nil {
		t.Fatalf("SYS_MPROTECT mappingChannel.call failed: %v", err)
	}
	<-done
	if gotSysno != unix.SYS_MPROTECT || gotArgs[0] != uint64(ar.Start) || gotArgs[1] != uint64(ar.Length()) || gotArgs[2] != uint64(hostarch.AccessType{Read: true, Execute: true}.Prot()) {
		t.Fatalf("SYS_MPROTECT wire = (sysno=%d args=%#x), want (%d, [%#x, %#x, %#x])",
			gotSysno, gotArgs[:3], unix.SYS_MPROTECT, ar.Start, ar.Length(), hostarch.AccessType{Read: true, Execute: true}.Prot())
	}
}
