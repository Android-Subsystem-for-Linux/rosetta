//go:build linux || android

package virtgpu

import (
	"slices"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const syncobjPageSize = 4096

type syncobjPoint struct {
	point  uint64
	fences []*hostdev.HostFence
}

type syncobjFenceHook struct {
	fence *hostdev.HostFence
	entry waiter.Entry
}

// drmSyncobj backs a Linux DRM timeline/binary syncobj shared across handles,
// exported syncobj FDs, and the host DisplayTrade SyncobjRegistry.
type drmSyncobj struct {
	userRefs   atomic.Int32
	refs       atomic.Int32
	socketPath string
	hostID     uint32
	carrierFD  int
	notifyFD   int
	page       []byte
	matPtr     *uint64
	sigPtr     *uint64

	mu              sync.Mutex
	closed          bool
	binarySet       bool
	binaryFences    []*hostdev.HostFence
	points          []syncobjPoint
	localMaxMat     uint64
	hostBarrier     uint64
	minPendingPoint atomic.Uint64
	fenceHooks      []*syncobjFenceHook
	wq              waiter.Queue
	notifyQ         waiter.Queue
	notifyEntry     waiter.Entry
}

type syncobjNotifyCB struct {
	sobj     *drmSyncobj
	notifyFD int
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT acquire sobj.mu
// or call back into fdnotifier.
func (cb syncobjNotifyCB) NotifyEvent(waiter.EventMask) {
	var drain [8]byte
	_, _ = unix.Read(cb.notifyFD, drain[:])
	cb.sobj.wq.Notify(waiter.ReadableEvents)
}

type syncobjFenceCB struct {
	sobj *drmSyncobj
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb syncobjFenceCB) NotifyEvent(waiter.EventMask) {
	cb.sobj.wq.Notify(waiter.ReadableEvents)
}

func newDrmSyncobj(socketPath string, hostID uint32, carrierFD, notifyFD int, initialSignaled bool) (*drmSyncobj, error) {
	page, err := unix.Mmap(carrierFD, 0, syncobjPageSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = unix.Close(carrierFD)
		_ = unix.Close(notifyFD)
		return nil, err
	}
	s := &drmSyncobj{
		socketPath: socketPath,
		hostID:     hostID,
		carrierFD:  carrierFD,
		notifyFD:   notifyFD,
		page:       page,
		matPtr:     (*uint64)(unsafe.Pointer(&page[0])),
		sigPtr:     (*uint64)(unsafe.Pointer(&page[8])),
		binarySet:  initialSignaled,
	}
	s.userRefs.Store(1)
	s.refs.Store(1)
	s.notifyEntry.Init(syncobjNotifyCB{sobj: s, notifyFD: notifyFD}, waiter.ReadableEvents)
	s.notifyQ.EventRegister(&s.notifyEntry)
	if err := fdnotifier.AddFD(int32(notifyFD), &s.notifyQ); err != nil {
		s.notifyQ.EventUnregister(&s.notifyEntry)
		_ = unix.Munmap(page)
		_ = unix.Close(carrierFD)
		_ = unix.Close(notifyFD)
		return nil, err
	}
	return s, nil
}

func (s *drmSyncobj) incRef() {
	s.userRefs.Add(1)
	s.refs.Add(1)
}

func (s *drmSyncobj) incWaiterRef() {
	s.refs.Add(1)
}

// decRef releases one user handle reference. When userRefs hits zero, pending
// background eventfd waiters are woken and cancelled; actual resource teardown
// occurs once total refs (including any unwinding waiters) reach zero.
func (s *drmSyncobj) decRef(conn *kumquatConn) {
	if s.userRefs.Add(-1) == 0 {
		s.mu.Lock()
		s.closed = true
		s.mu.Unlock()
		s.wq.Notify(waiter.ReadableEvents)
	}
	s.decWaiterRef(conn)
}

func (s *drmSyncobj) decWaiterRef(conn *kumquatConn) {
	if s.refs.Add(-1) != 0 {
		return
	}
	s.mu.Lock()
	s.closed = true
	hooks := s.fenceHooks
	s.fenceHooks = nil
	binFences := s.binaryFences
	s.binaryFences = nil
	pts := s.points
	s.points = nil
	notifyFD := s.notifyFD
	s.notifyFD = -1
	carrierFD := s.carrierFD
	s.carrierFD = -1
	page := s.page
	s.page = nil
	s.mu.Unlock()

	s.wq.Notify(waiter.ReadableEvents)
	for _, h := range hooks {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	for _, f := range binFences {
		f.DecRef()
	}
	for _, pt := range pts {
		for _, f := range pt.fences {
			f.DecRef()
		}
	}
	if notifyFD >= 0 {
		fdnotifier.RemoveFD(int32(notifyFD))
		s.notifyQ.EventUnregister(&s.notifyEntry)
		_ = unix.Close(notifyFD)
	}
	if page != nil {
		_ = unix.Munmap(page)
	}
	if carrierFD >= 0 {
		_ = unix.Close(carrierFD)
	}
	if conn != nil {
		_ = conn.syncDestroy(s.hostID)
	} else {
		sendOneShotSyncDestroy(s.socketPath, s.hostID)
	}
}

func atomicMaxUint64(ptr *uint64, val uint64) {
	for {
		cur := atomic.LoadUint64(ptr)
		if cur >= val {
			return
		}
		if atomic.CompareAndSwapUint64(ptr, cur, val) {
			return
		}
	}
}

func (s *drmSyncobj) sharedMaterialized() uint64 {
	return atomic.LoadUint64(s.matPtr)
}

func (s *drmSyncobj) sharedSignaled() uint64 {
	return atomic.LoadUint64(s.sigPtr)
}

func (s *drmSyncobj) hasLocalBlocker(point uint64) bool {
	minP := s.minPendingPoint.Load()
	return minP != 0 && minP <= point
}

func (s *drmSyncobj) updateMinPendingLocked() {
	var minPend uint64
	for _, pt := range s.points {
		if !allFencesSignaled(pt.fences) {
			minPend = pt.point
			break
		}
	}
	s.minPendingPoint.Store(minPend)
}

func (s *drmSyncobj) registerWaiter(e *waiter.Entry) {
	s.wq.EventRegister(e)
}

func (s *drmSyncobj) unregisterWaiter(e *waiter.Entry) {
	s.wq.EventUnregister(e)
}

func (s *drmSyncobj) hookFences(fences []*hostdev.HostFence) []*syncobjFenceHook {
	hooks := make([]*syncobjFenceHook, 0, len(fences))
	for _, f := range fences {
		if f.IsSignaled() {
			continue
		}
		f.IncRef()
		h := &syncobjFenceHook{fence: f}
		h.entry.Init(syncobjFenceCB{sobj: s}, waiter.ReadableEvents)
		hooks = append(hooks, h)
	}
	return hooks
}

func unregisterHooks(hooks []*syncobjFenceHook) {
	for _, h := range hooks {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
}

func filterPendingFences(fences []*hostdev.HostFence) []*hostdev.HostFence {
	var out []*hostdev.HostFence
	for _, f := range fences {
		if !f.IsSignaled() {
			f.IncRef()
			out = append(out, f)
		}
	}
	return out
}

func allFencesSignaled(fences []*hostdev.HostFence) bool {
	for _, f := range fences {
		if !f.IsSignaled() {
			return false
		}
	}
	return true
}

func (s *drmSyncobj) refreshLocalLocked() (droppedHooks []*syncobjFenceHook, droppedFences []*hostdev.HostFence) {
	// Prune signaled fence hooks.
	keptHooks := s.fenceHooks[:0]
	for _, h := range s.fenceHooks {
		if h.fence.IsSignaled() {
			droppedHooks = append(droppedHooks, h)
		} else {
			keptHooks = append(keptHooks, h)
		}
	}
	s.fenceHooks = keptHooks

	// Track any host-originated timeline point materialized beyond localMaxMat
	// that has not yet signaled so local points cannot advance sigPtr past it.
	sharedMat := s.sharedMaterialized()
	sharedSig := s.sharedSignaled()
	if sharedMat > s.localMaxMat && sharedMat > sharedSig && sharedMat > s.hostBarrier {
		s.hostBarrier = sharedMat
	}
	if sharedSig >= s.hostBarrier {
		s.hostBarrier = 0
	}

	// Advance shared signaled_point over contiguous signaled timeline entries
	// only when no earlier unsignaled host point is pending.
	maxSig := sharedSig
	if s.hostBarrier == 0 {
		for i := range s.points {
			pt := &s.points[i]
			if !allFencesSignaled(pt.fences) {
				break
			}
			if pt.point > maxSig {
				maxSig = pt.point
			}
		}
		if maxSig > sharedSig {
			atomicMaxUint64(s.sigPtr, maxSig)
		}
	}
	if maxSig > 0 {
		kept := s.points[:0]
		for _, pt := range s.points {
			if pt.point <= maxSig && allFencesSignaled(pt.fences) {
				droppedFences = append(droppedFences, pt.fences...)
				continue
			}
			kept = append(kept, pt)
		}
		s.points = kept
	}
	s.updateMinPendingLocked()
	if s.binarySet && allFencesSignaled(s.binaryFences) && len(s.binaryFences) > 0 {
		droppedFences = append(droppedFences, s.binaryFences...)
		s.binaryFences = nil
		atomic.StoreUint64(s.sigPtr, 1)
	}
	return droppedHooks, droppedFences
}

func (s *drmSyncobj) pointStatus(point uint64) (materialized, signaled bool) {
	if point > 0 && s.sharedSignaled() >= point && !s.hasLocalBlocker(point) {
		return true, true
	}
	s.mu.Lock()
	droppedHooks, droppedFences := s.refreshLocalLocked()
	switch {
	case point == 0:
		if s.binarySet {
			materialized = true
			signaled = allFencesSignaled(s.binaryFences)
		} else if s.sharedMaterialized() >= 1 {
			materialized = true
			signaled = s.sharedSignaled() >= 1
		}
	case s.sharedSignaled() >= point && !s.hasLocalBlocker(point):
		materialized = true
		signaled = true
	default:
		foundLocal := false
		for _, pt := range s.points {
			if pt.point >= point {
				foundLocal = true
				materialized = true
				signaled = s.hostBarrier == 0
				if signaled {
					for _, prev := range s.points {
						if prev.point > pt.point {
							break
						}
						if !allFencesSignaled(prev.fences) {
							signaled = false
							break
						}
					}
				}
				break
			}
		}
		if !foundLocal && s.sharedMaterialized() >= point {
			materialized = true
			signaled = s.sharedSignaled() >= point && !s.hasLocalBlocker(point)
		}
	}
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.DecRef()
	}
	return materialized, signaled
}

func (s *drmSyncobj) query(lastSubmitted bool) uint64 {
	if lastSubmitted {
		s.mu.Lock()
		maxPt := s.sharedMaterialized()
		if n := len(s.points); n > 0 && s.points[n-1].point > maxPt {
			maxPt = s.points[n-1].point
		}
		s.mu.Unlock()
		return maxPt
	}
	s.mu.Lock()
	droppedHooks, droppedFences := s.refreshLocalLocked()
	sig := s.sharedSignaled()
	if minP := s.minPendingPoint.Load(); minP != 0 && minP <= sig {
		sig = minP - 1
	}
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.DecRef()
	}
	return sig
}

// reset clears binary state and notifies host Kumquat (caller must hold drmFD.mu).
func (s *drmSyncobj) resetLockedConn(conn *kumquatConn) error {
	s.mu.Lock()
	oldHooks := s.fenceHooks
	s.fenceHooks = nil
	oldBin := s.binaryFences
	s.binaryFences = nil
	oldPts := s.points
	s.points = nil
	s.binarySet = false
	s.localMaxMat = 0
	s.hostBarrier = 0
	s.minPendingPoint.Store(0)
	atomic.StoreUint64(s.matPtr, 0)
	atomic.StoreUint64(s.sigPtr, 0)
	s.mu.Unlock()

	unregisterHooks(oldHooks)
	for _, f := range oldBin {
		f.DecRef()
	}
	for _, pt := range oldPts {
		for _, f := range pt.fences {
			f.DecRef()
		}
	}
	s.wq.Notify(waiter.ReadableEvents)
	return conn.syncSignalPoint(s.hostID, 0, kumquatSyncSignalFlagReset, -1)
}

// setPoint sets binary (point == 0) or timeline (point > 0) fences and forwards
// the materialization + optional host fence FD to Kumquat (caller holds drmFD.mu).
func (s *drmSyncobj) setPointLockedConn(conn *kumquatConn, point uint64, fences []*hostdev.HostFence, cancel <-chan struct{}) error {
	pending := filterPendingFences(fences)
	hostFD, finish, err := hostdev.ExportFencesHostFD(pending, false, cancel)
	if err != nil {
		for _, f := range pending {
			f.DecRef()
		}
		return err
	}
	newHooks := s.hookFences(pending)

	s.mu.Lock()
	var oldBin []*hostdev.HostFence
	var oldReplaced []*hostdev.HostFence
	if point == 0 {
		oldBin = s.binaryFences
		s.binaryFences = pending
		s.binarySet = true
		s.localMaxMat = 0
		s.hostBarrier = 0
		s.minPendingPoint.Store(0)
		atomic.StoreUint64(s.matPtr, 1)
		if len(pending) == 0 {
			atomic.StoreUint64(s.sigPtr, 1)
		} else {
			atomic.StoreUint64(s.sigPtr, 0)
		}
	} else {
		if sharedMat := s.sharedMaterialized(); sharedMat > s.localMaxMat && sharedMat > s.sharedSignaled() && sharedMat > s.hostBarrier {
			s.hostBarrier = sharedMat
		}
		idx, exact := slices.BinarySearchFunc(s.points, point, func(a syncobjPoint, target uint64) int {
			switch {
			case a.point < target:
				return -1
			case a.point > target:
				return 1
			default:
				return 0
			}
		})
		if exact {
			oldReplaced = s.points[idx].fences
			s.points[idx].fences = pending
		} else {
			s.points = slices.Insert(s.points, idx, syncobjPoint{point: point, fences: pending})
		}
		if point > s.localMaxMat {
			s.localMaxMat = point
		}
		atomicMaxUint64(s.matPtr, point)
		if len(pending) == 0 {
			droppedHooks, droppedFences := s.refreshLocalLocked()
			oldReplaced = append(oldReplaced, droppedFences...)
			s.mu.Unlock()
			unregisterHooks(droppedHooks)
			goto afterUpdate
		}
		s.updateMinPendingLocked()
	}
	s.fenceHooks = append(s.fenceHooks, newHooks...)
	s.mu.Unlock()

afterUpdate:
	for _, h := range newHooks {
		h.fence.Register(&h.entry)
	}
	for _, f := range oldBin {
		f.DecRef()
	}
	for _, f := range oldReplaced {
		f.DecRef()
	}
	err = conn.syncSignalPoint(s.hostID, point, 0, hostFD)
	if finish != nil {
		finish(err == nil)
	}
	s.wq.Notify(waiter.ReadableEvents)
	return err
}

// extractPointFencesLockedConn extracts the fences backing `point` (`0` = binary,
// `> 0` = timeline), returning (fences, true, nil) on success (empty fences =
// already signaled) or (nil, false, nil) if `point` is not materialized yet.
// Caller must hold drmFD.mu and owns one ref on every returned *hostdev.HostFence.
func (s *drmSyncobj) extractPointFencesLockedConn(conn *kumquatConn, point uint64) ([]*hostdev.HostFence, bool, error) {
	if point > 0 && s.sharedSignaled() >= point && !s.hasLocalBlocker(point) {
		return nil, true, nil
	}
	s.mu.Lock()
	droppedHooks, droppedFences := s.refreshLocalLocked()
	var local []*hostdev.HostFence
	found := false
	needHost := false
	switch {
	case point == 0:
		if s.binarySet {
			found = true
			local = filterPendingFences(s.binaryFences)
		} else if s.sharedSignaled() >= 1 {
			found = true
		}
	case s.sharedSignaled() >= point && !s.hasLocalBlocker(point):
		found = true
	default:
		for _, pt := range s.points {
			if pt.point >= point {
				found = true
				for _, prev := range s.points {
					if prev.point > pt.point {
						break
					}
					local = append(local, filterPendingFences(prev.fences)...)
				}
				if s.hostBarrier > 0 {
					needHost = true
				}
				break
			}
		}
	}
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.DecRef()
	}
	if found && !needHost {
		return local, true, nil
	}
	if !found {
		if point == 0 && s.sharedMaterialized() < 1 {
			return nil, false, nil
		}
		if point > 0 && s.sharedMaterialized() < point {
			return nil, false, nil
		}
	}
	hostFD, available, err := conn.syncExportPoint(s.hostID, point)
	if err != nil {
		for _, f := range local {
			f.DecRef()
		}
		return nil, false, err
	}
	if !available {
		if found {
			return local, true, nil
		}
		return nil, false, nil
	}
	if hostFD < 0 {
		return local, true, nil
	}
	hf, err := hostdev.NewHostFence(hostFD)
	if err != nil {
		for _, f := range local {
			f.DecRef()
		}
		return nil, false, err
	}
	return append(local, hf), true, nil
}

// syncobjFD implements a Linux DRM syncobj guest FD exported via
// DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD(flags=0) and passed between guest processes
// over Unix socket SCM_RIGHTS.
//
// +stateify savable
type syncobjFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	sobj *drmSyncobj `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*syncobjFD)(nil)

func newSyncobjFD(t *kernel.Task, sobj *drmSyncobj) (*vfs.FileDescription, error) {
	sobj.incRef()
	sf := &syncobjFD{sobj: sobj}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("drm_syncobj")
	defer vd.DecRef(t)
	if err := sf.file.Init(sf, linux.O_RDONLY, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		sobj.decRef(nil)
		return nil, err
	}
	return &sf.file, nil
}

func (sf *syncobjFD) Release(context.Context) {
	if sf.sobj != nil {
		sf.sobj.decRef(nil)
		sf.sobj = nil
	}
}
