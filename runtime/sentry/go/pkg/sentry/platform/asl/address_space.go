//go:build arm64

package asl

import (
	"context"
	"errors"
	"fmt"
	"math"
	"math/bits"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	hostedfiles "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/files"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/host"
	"golang.org/x/sys/unix"
	pkgcontext "gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/usage"
)

var (
	errDeadSubprocess        = errors.New("asl executor died")
	errDeadSubprocessContext = &platform.ContextError{
		Err:   errDeadSubprocess,
		Errno: unix.ECHILD,
	}
	errStuckContext = errors.New("asl context is stuck")
)

func corruptedSharedMemoryErr(msg string) *platform.ContextError {
	return &platform.ContextError{
		Err:   fmt.Errorf("asl corrupted shared memory: %s", msg),
		Errno: unix.EPERM,
	}
}

// AddressSpace implements platform.AddressSpace,
// platform.ProtectIfMappedAddressSpace, platform.ProcessNameObserver, and
// platform.ProcessPriorityObserver backed by a single hosted shim executor
// process.
type AddressSpace struct {
	platform.NoAddressSpaceIO

	platform   *Platform
	memoryFile *pgalloc.MemoryFile
	attachment *hostedhost.Attachment

	// Single contiguous protocol mapping (MappingRequest + MappingReply + DispatchQueue + ContextSlot[4096]).
	protocolRange memmap.FileRange
	protocolBuf   []byte
	mapping       mappingChannel
	queue         dispatchQueue
	slots         []hosted.ContextSlot

	// Refcount keeping this AddressSpace alive until both MM.Release() and every
	// Context referencing a slot have released.
	refs atomic.Int64

	// Pool lifecycle state (counted and idleAt protected by platform.pool.mu).
	phase       atomic.Uint32
	initialized atomic.Bool
	counted     bool
	idleAt      time.Time

	// Death & teardown coordination.
	dead        atomic.Bool
	deadOnce    sync.Once
	disposeOnce sync.Once
	disposeErr  error
	done        chan struct{}
	mappingMu   sync.Mutex

	// FD reclamation & pressure polling goroutine.
	reclaimWake       chan struct{}
	reclaimDone       chan struct{}
	reclaimTimerArmed bool // protected by mappingMu

	// On-demand execution thread scaling (threadMask covers maxNativeThreads = 128 slots).
	threadsMu     sync.Mutex
	threadMask    [2]uint64
	liveThreads   atomic.Int32
	awakeContexts atomic.Uint32

	// Context slot allocation & draining (protected by slotMu).
	slotMu         sync.Mutex
	allocatedSlots uint32
	slotFree       []uint32
	draining       []uint32

	// Process display name tracking (protected by nameMu, never held across Binder).
	nameMu      sync.Mutex
	nameGroups  []processGroupName
	desiredName string
	nameWake    chan struct{}

	// Process priority demotion tracking (protected by priorityMu, never held across Binder).
	priorityMu     sync.Mutex
	priorityGroups []processGroupPriority
	desiredNice    int
	priorityWake   chan struct{}
}

var _ platform.ProtectIfMappedAddressSpace = (*AddressSpace)(nil)

func (as *AddressSpace) initRefs() {
	as.refs.Store(1)
}

func (as *AddressSpace) incRef() {
	if v := as.refs.Add(1); v <= 1 {
		panic(fmt.Sprintf("asl: incrementing non-positive refcount %d", v))
	}
}

func (as *AddressSpace) decRef(destroy func()) {
	v := as.refs.Add(-1)
	if v < 0 {
		panic(fmt.Sprintf("asl: decrementing non-positive refcount %d", v))
	}
	if v == 0 && destroy != nil {
		destroy()
	}
}

func newAddressSpace(p *Platform) (result *AddressSpace, resultErr error) {
	if reused, err := p.pool.fetch(); err != nil || reused != nil {
		if err != nil {
			return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
		}
		return reused, nil
	}

	as := &AddressSpace{
		platform:     p,
		memoryFile:   p.memoryFile,
		done:         make(chan struct{}),
		reclaimWake:  make(chan struct{}, 1),
		reclaimDone:  make(chan struct{}),
		desiredName:  idleProcessName,
		nameWake:     make(chan struct{}, 1),
		desiredNice:  min(p.threadPriority, maxHostNice),
		priorityWake: make(chan struct{}, 1),
	}
	as.initRefs()
	// Publish idleProcessName before the first guest process name arrives.
	as.nameWake <- struct{}{}

	defer func() {
		if resultErr != nil {
			as.initialized.Store(false)
			as.decRef(as.releaseToPool)
			var contextErr *platform.ContextError
			if !errors.As(resultErr, &contextErr) {
				resultErr = &platform.ContextError{Err: resultErr, Errno: unix.EAGAIN}
			}
		}
	}()

	fr, err := as.memoryFile.Allocate(hosted.ProtocolBytes, pgalloc.AllocOpts{
		Kind:  usage.System,
		Dir:   pgalloc.TopDown,
		Align: hosted.ProtocolAlign,
		Phase: 0,
	})
	if err != nil {
		return nil, fmt.Errorf("allocate protocol region: %w", err)
	}
	as.protocolRange = fr

	buf, err := unix.Mmap(
		as.memoryFile.FD(),
		int64(fr.Start),
		int(hosted.ProtocolBytes),
		unix.PROT_READ|unix.PROT_WRITE,
		unix.MAP_SHARED,
	)
	if err != nil {
		return nil, fmt.Errorf("mmap protocol region: %w", err)
	}
	as.protocolBuf = buf
	as.mapping.init(
		(*hosted.MappingRequest)(unsafe.Pointer(&buf[hosted.MappingRequestOffset])),
		(*hosted.MappingReply)(unsafe.Pointer(&buf[hosted.MappingReplyOffset])),
	)
	as.queue.init(
		(*hosted.DispatchQueue)(unsafe.Pointer(&buf[hosted.DispatchQueueOffset])),
		p.disableFastPath,
	)
	as.slots = unsafe.Slice(
		(*hosted.ContextSlot)(unsafe.Pointer(&buf[hosted.ContextSlotsOffset])),
		hosted.MaxContextSlots,
	)

	features := cpuid.HostFeatureSet()
	bootstrap := &hostedpb.ExecutorBootstrap{
		MinimumCapacity:    p.host.LogicalCapacity(),
		ProtocolFileOffset: fr.Start,
		MemoryFileId:       int32(as.memoryFile.FD()),
		DeepSleepTicks:     p.deepSleepTicks,
		MaximumThreads:     uint32(p.nativeThreads),
		Hwcap1:             features.AllowedHWCap1(),
		ThreadPriority:     int32(p.threadPriority),
	}
	attachment, err := p.host.Attach(context.Background(), bootstrap, as.memoryFile)
	if err != nil {
		return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
	}
	as.attachment = attachment
	p.pool.registerSession(attachment.ID, as)

	go as.watch()
	go as.reclaimFiles()

	as.initialized.Store(true)
	if !as.alive() {
		return nil, &platform.ContextError{Err: errDeadSubprocess, Errno: unix.EAGAIN}
	}
	if err := as.createInitialThread(); err != nil {
		return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
	}
	if !p.pool.acquire(as) {
		return nil, &platform.ContextError{Err: errDeadSubprocess, Errno: unix.EAGAIN}
	}
	return as, nil
}

func (as *AddressSpace) createInitialThread() error {
	as.threadsMu.Lock()
	defer as.threadsMu.Unlock()
	if _, err := as.attachment.CreateThread(0); err != nil {
		return err
	}
	as.threadMask[0] |= 1
	as.liveThreads.Store(1)
	return nil
}

func (as *AddressSpace) allocThreadIDLocked() (int, bool) {
	limit := as.platform.nativeThreads
	for word := range as.threadMask {
		free := ^as.threadMask[word]
		if free == 0 {
			continue
		}
		bit := bits.TrailingZeros64(free)
		id := word*64 + bit
		if id >= limit {
			return 0, false
		}
		as.threadMask[word] |= uint64(1) << bit
		return id, true
	}
	return 0, false
}

// ensureExecThread scales execution threads on demand up to min(nativeThreads, awakeContexts).
func (as *AddressSpace) ensureExecThread() {
	if as.dead.Load() {
		return
	}
	target := min(as.platform.nativeThreads, int(as.awakeContexts.Load()))
	as.threadsMu.Lock()
	created := bits.OnesCount64(as.threadMask[0]) + bits.OnesCount64(as.threadMask[1])
	if created >= target || created >= as.platform.nativeThreads || as.dead.Load() {
		as.threadsMu.Unlock()
		return
	}
	id, ok := as.allocThreadIDLocked()
	as.threadsMu.Unlock()
	if !ok {
		return
	}

	if _, err := as.attachment.CreateThread(uint64(id)); err != nil {
		log.Warningf("asl: failed to create execution thread %d: %v", id, err)
		as.threadsMu.Lock()
		as.threadMask[id/64] &^= uint64(1) << (id % 64)
		as.threadsMu.Unlock()
		return
	}
	as.liveThreads.Add(1)
}

func (as *AddressSpace) incAwakeContexts() {
	as.awakeContexts.Add(1)
}

func (as *AddressSpace) decAwakeContexts() {
	as.awakeContexts.Add(^uint32(0))
}

func (as *AddressSpace) alive() bool {
	if as.dead.Load() {
		return false
	}
	if as.attachment == nil {
		return false
	}
	select {
	case <-as.attachment.Done():
		as.markDead()
		return false
	default:
		return true
	}
}

func (as *AddressSpace) markDead() {
	as.deadOnce.Do(func() {
		as.dead.Store(true)
		as.mapping.markDead()
		as.queue.wakeAll()
		if len(as.slots) > 0 {
			as.slotMu.Lock()
			n := as.allocatedSlots
			as.slotMu.Unlock()
			for i := range n {
				slot := &as.slots[i]
				atomic.SwapUint32(&slot.Doorbell, hosted.DoorbellUnexpectedDeath)
				futexWake(&slot.Doorbell, math.MaxInt32)
			}
		}
	})
}

// kill marks the AddressSpace dead first (unblocking any in-flight MappingChannel
// or ContextSlot waiters), then revokes the executor.
func (as *AddressSpace) kill() {
	as.markDead()
	if as.attachment != nil {
		as.attachment.Revoke()
	}
}

func (as *AddressSpace) interruptThread(threadID uint32) error {
	if as.attachment == nil {
		return unix.ESRCH
	}
	err := as.attachment.Interrupt(uint64(threadID))
	if err != nil && !as.alive() {
		return unix.ESRCH
	}
	return err
}

func (as *AddressSpace) watch() {
	<-as.attachment.Done()
	as.markDead()
	if cb := as.platform.addressSpaceDiedCallback(); cb != nil && executorPhase(as.phase.Load()) != executorRetiring {
		cb(as)
	}
	close(as.done)
}

func (as *AddressSpace) reclaimFiles() {
	defer close(as.reclaimDone)
	age := time.NewTimer(hostedfiles.ReclaimInterval)
	age.Stop()
	defer age.Stop()
	pressure := time.NewTimer(as.attachment.PressureInitialDelay())
	defer pressure.Stop()
	pressureEventPending := false
	publishedName := ""
	nameKnown := true
	publishedNice := as.baseNice()
	priorityKnown := true

	for {
		var pendingPressure *hostedhost.Snapshot
		select {
		case <-as.done:
			return
		case <-as.reclaimWake:
		case <-age.C:
		case <-as.attachment.PressureWake():
			if !pressureEventPending {
				pressureEventPending = true
				pressure.Reset(as.attachment.PressureEventDelay(time.Now()))
			}
			continue
		case <-pressure.C:
			event := pressureEventPending
			pressureEventPending = false
			snap, notify, nextDelay, err := as.attachment.SamplePressure(event)
			if err != nil {
				log.Warningf("executor %s FD pressure scan: %v", as.attachment.ID, err)
			}
			pressure.Reset(nextDelay)
			if !notify {
				continue
			}
			pendingPressure = &snap
		case <-as.nameWake:
			as.nameMu.Lock()
			name := as.desiredName
			as.nameMu.Unlock()
			if !nameKnown || name != publishedName {
				if err := as.attachment.SetProcessName(name); err != nil {
					nameKnown = false
					log.Warningf("executor %s process name %q: %v", as.attachment.ID, name, err)
				} else {
					publishedName = name
					nameKnown = true
				}
			}
			continue
		case <-as.priorityWake:
			as.priorityMu.Lock()
			nice := as.desiredNice
			as.priorityMu.Unlock()
			if !priorityKnown || nice != publishedNice {
				if err := as.attachment.SetProcessPriority(nice); err != nil {
					priorityKnown = false
					log.Warningf("executor %s process priority %d: %v", as.attachment.ID, nice, err)
				} else {
					publishedNice = nice
					priorityKnown = true
				}
			}
			continue
		}

		var nextDelay time.Duration
		as.mappingMu.Lock()
		if as.alive() {
			if pendingPressure != nil {
				as.attachment.ApplyPressure(*pendingPressure)
			}
			if err := as.attachment.ReclaimFiles(false); err != nil {
				log.Warningf("executor %s FD reclaim failed; killing executor: %v", as.attachment.ID, err)
				as.kill()
				as.reclaimTimerArmed = false
			} else if delay, pending := as.attachment.ReclaimDelay(); pending {
				nextDelay = delay
				as.reclaimTimerArmed = true
			} else {
				as.reclaimTimerArmed = false
			}
		} else {
			as.reclaimTimerArmed = false
		}
		as.mappingMu.Unlock()

		if nextDelay > 0 {
			age.Reset(nextDelay)
		} else {
			age.Stop()
		}
	}
}

func (as *AddressSpace) wakeReclaim() {
	if as.attachment.NeedsReclaim() {
		select {
		case as.reclaimWake <- struct{}{}:
		default:
		}
		return
	}
	if !as.reclaimTimerArmed {
		if _, pending := as.attachment.ReclaimDelay(); pending {
			select {
			case as.reclaimWake <- struct{}{}:
			default:
			}
		}
	}
}

func (as *AddressSpace) mappingCallLocked(sysno uintptr, args ...arch.SyscallArgument) error {
	if !as.alive() {
		return errDeadSubprocess
	}
	mapped := false
	if sysno == unix.SYS_MMAP && len(args) >= 6 {
		if err := as.attachment.BeginMapping(uint64(args[4].Value)); err != nil {
			return err
		}
		defer func() {
			as.attachment.FinishMapping(
				uint64(args[0].Value),
				uint64(args[1].Value),
				uint64(args[4].Value),
				mapped,
			)
			as.wakeReclaim()
		}()
	}
	if _, err := as.mapping.call(&as.dead, sysno, args...); err != nil {
		return err
	}
	mapped = true
	if sysno == unix.SYS_MUNMAP && len(args) >= 2 {
		as.attachment.Unmapped(uint64(args[0].Value), uint64(args[1].Value))
		as.wakeReclaim()
	}
	return nil
}

// MapFile implements platform.AddressSpace.MapFile.
func (as *AddressSpace) MapFile(addr hostarch.Addr, f memmap.File, fr memmap.FileRange, at hostarch.AccessType, precommit bool) error {
	fd, err := f.DataFD(fr)
	if err != nil {
		return err
	}
	offset := fr.Start
	if bo, ok := f.(interface{ BaseOffset() uint64 }); ok {
		baseOff := bo.BaseOffset()
		if baseOff > math.MaxUint64-offset || offset+baseOff > math.MaxInt64 {
			return unix.EINVAL
		}
		offset += baseOff
	}
	flags := unix.MAP_FIXED
	if precommit {
		flags |= unix.MAP_POPULATE
	}
	shareFlag := unix.MAP_SHARED
	if !at.Write {
		if req, ok := f.(interface{ RequiresSharedMapping() bool }); !ok || !req.RequiresSharedMapping() {
			// Read-only mappings never CoW on Linux, so MAP_PRIVATE still observes
			// live page-cache updates while avoiding EPERM on O_RDWR F_SEAL_WRITE memfds.
			shareFlag = unix.MAP_PRIVATE
		}
	}
	args := []arch.SyscallArgument{
		{Value: uintptr(addr)},
		{Value: uintptr(fr.Length())},
		{Value: uintptr(at.Prot())},
		{Value: uintptr(flags | shareFlag)},
		{Value: uintptr(fd)},
		{Value: uintptr(offset)},
	}
	if as.dead.Load() {
		return errDeadSubprocess
	}
	as.mappingMu.Lock()
	defer as.mappingMu.Unlock()
	if as.dead.Load() {
		return errDeadSubprocess
	}
	if err := as.attachment.PrepareMapping(f, fd, at.Write); err != nil {
		return err
	}
	return as.mappingCallLocked(unix.SYS_MMAP, args...)
}

// Unmap implements platform.AddressSpace.Unmap.
func (as *AddressSpace) Unmap(addr hostarch.Addr, length uint64) {
	if as.dead.Load() {
		return
	}
	as.mappingMu.Lock()
	err := as.mappingCallLocked(
		unix.SYS_MUNMAP,
		arch.SyscallArgument{Value: uintptr(addr)},
		arch.SyscallArgument{Value: uintptr(length)},
	)
	as.mappingMu.Unlock()
	if err != nil && !errors.Is(err, errDeadSubprocess) {
		panic(fmt.Sprintf("asl: munmap(%#x, %#x) failed: %v", addr, length, err))
	}
}

// ProtectIfMapped implements platform.ProtectIfMappedAddressSpace.
func (as *AddressSpace) ProtectIfMapped(ar hostarch.AddrRange, at hostarch.AccessType) {
	if as.dead.Load() || ar.Length() == 0 {
		return
	}
	as.mappingMu.Lock()
	err := as.mappingCallLocked(
		unix.SYS_MPROTECT,
		arch.SyscallArgument{Value: uintptr(ar.Start)},
		arch.SyscallArgument{Value: uintptr(ar.Length())},
		arch.SyscallArgument{Value: uintptr(at.Prot())},
	)
	as.mappingMu.Unlock()
	if err != nil && !errors.Is(err, errDeadSubprocess) {
		panic(fmt.Sprintf("asl: mprotect(%#x, %#x, %#x) failed: %v", ar.Start, ar.Length(), at.Prot(), err))
	}
}

// Release implements platform.AddressSpace.Release.
func (as *AddressSpace) Release() {
	as.phase.Store(uint32(executorCleaning))
	if as.alive() {
		// Unmapping [0, StubStart) triggers shim full_guest_unmap, which suspends
		// and drains all execution/affine threads and flushes the L1 code arena.
		as.Unmap(0, hosted.StubStart)
	}
	as.decRef(as.releaseToPool)
}

func (as *AddressSpace) releaseToPool() {
	if as.attachment == nil {
		as.platform.pool.dispose(as)
		return
	}
	as.mappingMu.Lock()
	err := as.attachment.ReclaimFiles(true)
	as.mappingMu.Unlock()
	if err == nil && as.alive() {
		as.resetForReuse()
		if as.platform.pool.put(as) {
			return
		}
	}
	as.platform.pool.enqueueRetire(as)
}

func (as *AddressSpace) dispose() error {
	as.disposeOnce.Do(func() {
		as.phase.Store(uint32(executorRetiring))
		defer func() {
			if as.attachment != nil {
				as.platform.pool.unregisterSession(as.attachment.ID)
			}
		}()
		if as.attachment != nil {
			if err := as.attachment.Close(); err != nil {
				// Return before munmapping protocolBuf or DecRef'ing protocolRange so
				// unconfirmed shared allocations are never reclaimed or reused.
				as.disposeErr = fmt.Errorf("asl: executor death was not confirmed; shared memory cannot be reclaimed: %w", err)
				return
			}
			<-as.done
			<-as.reclaimDone
			as.mappingMu.Lock()
			as.attachment.CloseFiles()
			as.mappingMu.Unlock()
		}
		if as.protocolBuf != nil {
			_ = unix.Munmap(as.protocolBuf)
			as.protocolBuf = nil
		}
		if as.protocolRange.Length() > 0 {
			as.memoryFile.DecRef(as.protocolRange)
			as.protocolRange = memmap.FileRange{}
		}
	})
	return as.disposeErr
}

// PreFork implements platform.AddressSpace.PreFork.
func (*AddressSpace) PreFork() {}

// PostFork implements platform.AddressSpace.PostFork.
func (*AddressSpace) PostFork() {}

// PrepareForPtrace implements platform.AddressSpace.PrepareForPtrace.
func (*AddressSpace) PrepareForPtrace(pkgcontext.Context, platform.MemoryManager) error {
	return nil
}

// UserModifiedGS implements platform.AddressSpace.UserModifiedGS.
func (*AddressSpace) UserModifiedGS(pkgcontext.Context, platform.MemoryManager) error {
	return nil
}
