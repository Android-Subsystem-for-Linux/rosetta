//go:build linux || android

package virtgpu

import (
	"slices"
	"sync"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const syncobjPageSize = 4096

type syncobjPoint struct {
	point  uint64
	fences []*hostFence
}

type syncobjFenceHook struct {
	fence *hostFence
	entry waiter.Entry
}

// drmSyncobj backs a Linux DRM timeline/binary syncobj shared across handles,
// exported syncobj FDs, and the host DisplayRole SyncobjRegistry.
type drmSyncobj struct {
	refs       atomic.Int32
	socketPath string
	hostID     uint32
	carrierFD  int
	notifyFD   int
	page       []byte
	matPtr     *uint64
	sigPtr     *uint64

	mu           sync.Mutex
	closed       bool
	binarySet    bool
	binaryFences []*hostFence
	points       []syncobjPoint
	fenceHooks   []*syncobjFenceHook
	wq           waiter.Queue
	notifyQ      waiter.Queue
	notifyEntry  waiter.Entry
	notifyWatch  bool
}

type syncobjNotifyCB struct {
	sobj *drmSyncobj
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb syncobjNotifyCB) NotifyEvent(waiter.EventMask) {
	var drain [8]byte
	_, _ = unix.Read(cb.sobj.notifyFD, drain[:])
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
	s.refs.Store(1)
	s.notifyEntry.Init(syncobjNotifyCB{sobj: s}, waiter.ReadableEvents)
	if err := fdnotifier.AddFD(int32(notifyFD), &s.notifyQ); err != nil {
		_ = unix.Munmap(page)
		_ = unix.Close(carrierFD)
		_ = unix.Close(notifyFD)
		return nil, err
	}
	return s, nil
}

func (s *drmSyncobj) incRef() {
	s.refs.Add(1)
}

// decRef releases one reference. When refs hits zero, conn (if non-nil and
// caller holds its drmFD lock) is used to notify host SYNC_DESTROY; otherwise
// a one-shot control message is sent to socketPath.
func (s *drmSyncobj) decRef(conn *kumquatConn) {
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
	if s.notifyWatch {
		s.notifyQ.EventUnregister(&s.notifyEntry)
		s.notifyWatch = false
	}
	notifyFD := s.notifyFD
	s.notifyFD = -1
	carrierFD := s.carrierFD
	s.carrierFD = -1
	page := s.page
	s.page = nil
	s.mu.Unlock()

	s.wq.Notify(waiter.ReadableEvents)
	for _, h := range hooks {
		h.fence.unregister(&h.entry)
		h.fence.decRef()
	}
	for _, f := range binFences {
		f.decRef()
	}
	for _, pt := range pts {
		for _, f := range pt.fences {
			f.decRef()
		}
	}
	if notifyFD >= 0 {
		fdnotifier.RemoveFD(int32(notifyFD))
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

func (s *drmSyncobj) ensureNotifyWatch() {
	s.mu.Lock()
	needUpdate := false
	notifyFD := s.notifyFD
	if notifyFD >= 0 && !s.notifyWatch && !s.closed {
		s.notifyQ.EventRegister(&s.notifyEntry)
		s.notifyWatch = true
		needUpdate = true
	}
	s.mu.Unlock()
	if needUpdate {
		_ = fdnotifier.UpdateFD(int32(notifyFD))
	}
}

func (s *drmSyncobj) registerWaiter(e *waiter.Entry) {
	s.wq.EventRegister(e)
	s.ensureNotifyWatch()
}

func (s *drmSyncobj) unregisterWaiter(e *waiter.Entry) {
	s.wq.EventUnregister(e)
}

func (s *drmSyncobj) hookFences(fences []*hostFence) []*syncobjFenceHook {
	hooks := make([]*syncobjFenceHook, 0, len(fences))
	for _, f := range fences {
		if f.isSignaled() {
			continue
		}
		f.incRef()
		h := &syncobjFenceHook{fence: f}
		h.entry.Init(syncobjFenceCB{sobj: s}, waiter.ReadableEvents)
		hooks = append(hooks, h)
	}
	return hooks
}

func unregisterHooks(hooks []*syncobjFenceHook) {
	for _, h := range hooks {
		h.fence.unregister(&h.entry)
		h.fence.decRef()
	}
}

func filterPendingFences(fences []*hostFence) []*hostFence {
	var out []*hostFence
	for _, f := range fences {
		if !f.isSignaled() {
			f.incRef()
			out = append(out, f)
		}
	}
	return out
}

func allFencesSignaled(fences []*hostFence) bool {
	for _, f := range fences {
		if !f.isSignaled() {
			return false
		}
	}
	return true
}

func (s *drmSyncobj) refreshLocalLocked() (droppedHooks []*syncobjFenceHook, droppedFences []*hostFence) {
	// Prune signaled fence hooks.
	keptHooks := s.fenceHooks[:0]
	for _, h := range s.fenceHooks {
		if h.fence.isSignaled() {
			droppedHooks = append(droppedHooks, h)
		} else {
			keptHooks = append(keptHooks, h)
		}
	}
	s.fenceHooks = keptHooks

	// Advance shared signaled_point over contiguous signaled timeline entries.
	maxSig := s.sharedSignaled()
	for i := range s.points {
		pt := &s.points[i]
		if !allFencesSignaled(pt.fences) {
			break
		}
		if pt.point > maxSig {
			maxSig = pt.point
		}
	}
	if maxSig > 0 {
		atomicMaxUint64(s.sigPtr, maxSig)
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
	if s.binarySet && allFencesSignaled(s.binaryFences) && len(s.binaryFences) > 0 {
		droppedFences = append(droppedFences, s.binaryFences...)
		s.binaryFences = nil
		atomic.StoreUint64(s.sigPtr, 1)
	}
	return droppedHooks, droppedFences
}

func (s *drmSyncobj) pointStatus(point uint64) (materialized, signaled bool) {
	if point > 0 && s.sharedSignaled() >= point {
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
	case s.sharedSignaled() >= point:
		materialized = true
		signaled = true
	default:
		foundLocal := false
		for _, pt := range s.points {
			if pt.point >= point {
				foundLocal = true
				materialized = true
				signaled = true
				for _, prev := range s.points {
					if prev.point > pt.point {
						break
					}
					if !allFencesSignaled(prev.fences) {
						signaled = false
						break
					}
				}
				break
			}
		}
		if !foundLocal && s.sharedMaterialized() >= point {
			materialized = true
			signaled = s.sharedSignaled() >= point
		}
	}
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.decRef()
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
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.decRef()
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
	atomic.StoreUint64(s.matPtr, 0)
	atomic.StoreUint64(s.sigPtr, 0)
	s.mu.Unlock()

	unregisterHooks(oldHooks)
	for _, f := range oldBin {
		f.decRef()
	}
	for _, pt := range oldPts {
		for _, f := range pt.fences {
			f.decRef()
		}
	}
	s.wq.Notify(waiter.ReadableEvents)
	return conn.syncSignalPoint(s.hostID, 0, kumquatSyncSignalFlagReset, -1)
}

// setPoint sets binary (point == 0) or timeline (point > 0) fences and forwards
// the materialization + optional host fence FD to Kumquat (caller holds drmFD.mu).
func (s *drmSyncobj) setPointLockedConn(conn *kumquatConn, point uint64, fences []*hostFence) error {
	pending := filterPendingFences(fences)
	hostFD, finish, err := exportFencesHostFD(pending, false)
	if err != nil {
		for _, f := range pending {
			f.decRef()
		}
		return err
	}
	newHooks := s.hookFences(pending)

	s.mu.Lock()
	var oldBin []*hostFence
	var oldReplaced []*hostFence
	if point == 0 {
		oldBin = s.binaryFences
		s.binaryFences = pending
		s.binarySet = true
		atomic.StoreUint64(s.matPtr, 1)
		if len(pending) == 0 {
			atomic.StoreUint64(s.sigPtr, 1)
		} else {
			atomic.StoreUint64(s.sigPtr, 0)
		}
	} else {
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
		atomicMaxUint64(s.matPtr, point)
		if len(pending) == 0 {
			droppedHooks, droppedFences := s.refreshLocalLocked()
			oldReplaced = append(oldReplaced, droppedFences...)
			s.mu.Unlock()
			unregisterHooks(droppedHooks)
			goto afterUpdate
		}
	}
	s.fenceHooks = append(s.fenceHooks, newHooks...)
	s.mu.Unlock()

afterUpdate:
	for _, h := range newHooks {
		h.fence.register(&h.entry)
	}
	for _, f := range oldBin {
		f.decRef()
	}
	for _, f := range oldReplaced {
		f.decRef()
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
// Caller must hold drmFD.mu and owns one ref on every returned *hostFence.
func (s *drmSyncobj) extractPointFencesLockedConn(conn *kumquatConn, point uint64) ([]*hostFence, bool, error) {
	if point > 0 && s.sharedSignaled() >= point {
		return nil, true, nil
	}
	s.mu.Lock()
	droppedHooks, droppedFences := s.refreshLocalLocked()
	var local []*hostFence
	found := false
	switch {
	case point == 0:
		if s.binarySet {
			found = true
			local = filterPendingFences(s.binaryFences)
		} else if s.sharedSignaled() >= 1 {
			found = true
		}
	case s.sharedSignaled() >= point:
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
				break
			}
		}
	}
	s.mu.Unlock()
	unregisterHooks(droppedHooks)
	for _, f := range droppedFences {
		f.decRef()
	}
	if found {
		return local, true, nil
	}
	if point == 0 && s.sharedMaterialized() < 1 {
		return nil, false, nil
	}
	if point > 0 && s.sharedMaterialized() < point {
		return nil, false, nil
	}
	hostFD, available, err := conn.syncExportPoint(s.hostID, point)
	if err != nil || !available {
		return nil, available, err
	}
	if hostFD < 0 {
		return nil, true, nil
	}
	hf, err := newHostFence(hostFD)
	if err != nil {
		return nil, false, err
	}
	return []*hostFence{hf}, true, nil
}

// syncobjFD implements a Linux DRM syncobj guest FD exported via
// DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD(flags=0). Guest userspace cannot read, write,
// or mmap it; passing it over a host Unix socket (Wayland
// wp_linux_drm_syncobj_manager_v1.import_timeline) exports the underlying host
// carrier memfd whose (st_dev, st_ino) resolves in DisplayRole's SyncobjRegistry.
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

// ExportHostFD returns the host carrier memfd so Wayland's import_timeline
// resolves this syncobj directly in DisplayRole's SyncobjRegistry.
func (sf *syncobjFD) ExportHostFD() (int, func(bool), error) {
	if sf.sobj == nil {
		return -1, nil, linuxerr.EBADF
	}
	sf.sobj.mu.Lock()
	fd := sf.sobj.carrierFD
	sf.sobj.mu.Unlock()
	if fd < 0 {
		return -1, nil, linuxerr.EBADF
	}
	return fd, nil, nil
}
