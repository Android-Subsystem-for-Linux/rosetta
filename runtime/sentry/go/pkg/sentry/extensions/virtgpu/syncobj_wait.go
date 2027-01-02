//go:build linux || android

package virtgpu

import (
	"errors"
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/eventfd"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const maxSyncobjEventfdWaiters = 128

func (c *drmFD) ioctlSyncobjWait(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjWait]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 28) != 0 {
		return linuxerr.EINVAL
	}
	count := hostdev.U32At(buf[:], 16)
	flags := hostdev.U32At(buf[:], 20)
	timeoutNsec := int64(hostdev.U64At(buf[:], 8))
	handles, err := readU32Array(t, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), count)
	if err != nil {
		return err
	}
	points := make([]uint64, count)
	first, err := c.waitSyncobjs(t, handles, points, flags, timeoutNsec)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 24, first)
	return hostdev.CopyOutStruct(t, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlSyncobjTimelineWait(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjTimelineWait]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 36) != 0 {
		return linuxerr.EINVAL
	}
	count := hostdev.U32At(buf[:], 24)
	flags := hostdev.U32At(buf[:], 28)
	timeoutNsec := int64(hostdev.U64At(buf[:], 16))
	handles, err := readU32Array(t, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), count)
	if err != nil {
		return err
	}
	points, err := readU64Array(t, io, hostarch.Addr(hostdev.U64At(buf[:], 8)), count)
	if err != nil {
		return err
	}
	first, err := c.waitSyncobjs(t, handles, points, flags, timeoutNsec)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 32, first)
	return hostdev.CopyOutStruct(t, io, addr, buf[:], usize)
}

type wakeChanNotify chan struct{}

func (ch wakeChanNotify) NotifyEvent(waiter.EventMask) {
	select {
	case ch <- struct{}{}:
	default:
	}
}

func (c *drmFD) waitSyncobjs(t *kernel.Task, handles []uint32, points []uint64, flags uint32, timeoutNsec int64) (uint32, error) {
	if flags&^uint32(drmSyncobjWaitFlagsValidMask) != 0 {
		return 0, linuxerr.EINVAL
	}
	c.mu.Lock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err == nil {
		for _, s := range sobjs {
			s.incRef()
		}
	}
	c.mu.Unlock()
	if err != nil {
		return 0, err
	}
	defer func() {
		for _, s := range sobjs {
			s.decRef(nil)
		}
	}()

	return waitSyncobjSlice(t, sobjs, points, flags, timeoutNsec)
}

func waitSyncobjSlice(t *kernel.Task, sobjs []*drmSyncobj, points []uint64, flags uint32, timeoutNsec int64) (uint32, error) {
	waitAll := flags&drmSyncobjWaitFlagsWaitAll != 0
	waitAvailable := flags&drmSyncobjWaitFlagsWaitAvailable != 0
	waitForSubmit := flags&drmSyncobjWaitFlagsWaitForSubmit != 0

	check := func() (done bool, first uint32, err error) {
		allReady := true
		for i, sobj := range sobjs {
			mat, sig := sobj.pointStatus(points[i])
			if !mat && !waitForSubmit && !waitAvailable {
				return false, 0, linuxerr.EINVAL
			}
			ready := sig
			if waitAvailable {
				ready = mat
			}
			if ready {
				if !waitAll {
					return true, uint32(i), nil
				}
			} else {
				allReady = false
			}
		}
		if waitAll && allReady {
			return true, 0, nil
		}
		return false, 0, nil
	}

	if done, first, err := check(); err != nil || done {
		return first, err
	}
	if timeoutNsec <= 0 {
		return 0, linuxerr.ETIME
	}
	haveDeadline := timeoutNsec != math.MaxInt64
	if haveDeadline && timeoutNsec <= t.Kernel().MonotonicClock().Now().Nanoseconds() {
		return 0, linuxerr.ETIME
	}

	ch := make(chan struct{}, 1)
	entries := make([]waiter.Entry, len(sobjs))
	for i, sobj := range sobjs {
		entries[i].Init(wakeChanNotify(ch), waiter.ReadableEvents)
		sobj.registerWaiter(&entries[i])
	}
	defer func() {
		for i, sobj := range sobjs {
			sobj.unregisterWaiter(&entries[i])
		}
	}()

	deadline := ktime.FromNanoseconds(timeoutNsec)
	for {
		if done, first, err := check(); err != nil || done {
			return first, err
		}
		if err := t.BlockWithDeadline(ch, haveDeadline, deadline); err != nil {
			if errors.Is(err, linuxerr.ETIMEDOUT) {
				return 0, linuxerr.ETIME
			}
			return 0, linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}

func (c *drmFD) ioctlSyncobjEventfd(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjEventfd]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 20) != 0 {
		return linuxerr.EINVAL
	}
	handle := hostdev.U32At(buf[:], 0)
	flags := hostdev.U32At(buf[:], 4)
	point := hostdev.U64At(buf[:], 8)
	fdNum := int32(hostdev.U32At(buf[:], 16))
	if flags&^uint32(drmSyncobjWaitFlagsWaitAvailable) != 0 {
		return linuxerr.EINVAL
	}
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EBADF
	}
	efd, ok := file.Impl().(*eventfd.EventFileDescription)
	if !ok {
		file.DecRef(t)
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	sobj, ok := c.syncobjs[handle]
	if ok {
		sobj.incWaiterRef()
	}
	c.mu.Unlock()
	if !ok {
		file.DecRef(t)
		return linuxerr.ENOENT
	}

	waitAvail := flags&drmSyncobjWaitFlagsWaitAvailable != 0
	ready := func() bool {
		mat, sig := sobj.pointStatus(point)
		if waitAvail {
			return mat
		}
		return sig
	}

	if ready() {
		err := efd.Signal(1)
		file.DecRef(t)
		sobj.decWaiterRef(nil)
		return err
	}

	if c.dev.eventfdWaiters.Add(1) > maxSyncobjEventfdWaiters {
		c.dev.eventfdWaiters.Add(-1)
		file.DecRef(t)
		sobj.decWaiterRef(nil)
		return linuxerr.ENOMEM
	}

	supCtx := t.Kernel().SupervisorContext()
	done := c.dev.done
	go func() {
		defer c.dev.eventfdWaiters.Add(-1)
		defer file.DecRef(supCtx)
		defer sobj.decWaiterRef(nil)
		ch := make(chan struct{}, 1)
		var entry waiter.Entry
		entry.Init(wakeChanNotify(ch), waiter.ReadableEvents)
		sobj.registerWaiter(&entry)
		defer sobj.unregisterWaiter(&entry)
		for {
			if ready() {
				_ = efd.Signal(1)
				return
			}
			sobj.mu.Lock()
			closed := sobj.closed
			sobj.mu.Unlock()
			if closed {
				return
			}
			select {
			case <-ch:
			case <-done:
				return
			}
		}
	}()
	return nil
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

func (s *drmSyncobj) registerWaiter(e *waiter.Entry) {
	s.wq.EventRegister(e)
	var toAttach []*fenceHook
	s.mu.Lock()
	s.wqWaiters++
	if !s.closed {
		if !s.binaryHooked && len(s.binaryFences) > 0 {
			toAttach = append(toAttach, s.hookFencesLocked(s.binaryFences)...)
			s.binaryHooked = true
		}
		for i := range s.points {
			if !s.points[i].hooked && len(s.points[i].fences) > 0 {
				toAttach = append(toAttach, s.hookFencesLocked(s.points[i].fences)...)
				s.points[i].hooked = true
			}
		}
	}
	s.mu.Unlock()
	attachFenceHooks(toAttach)
}

func (s *drmSyncobj) unregisterWaiter(e *waiter.Entry) {
	s.wq.EventUnregister(e)
	s.mu.Lock()
	s.wqWaiters--
	s.mu.Unlock()
}

func (s *drmSyncobj) hookFencesLocked(fences []*hostdev.HostFence) []*fenceHook {
	var added []*fenceHook
	for _, f := range fences {
		if f.IsSignaled() {
			continue
		}
		f.IncRef() // owned by s.fenceHooks (released by detach)
		f.IncRef() // temporary ref for caller's attachFenceHooks
		h := &fenceHook{fence: f}
		h.entry.Init(syncobjFenceCB{sobj: s}, waiter.ReadableEvents)
		s.fenceHooks = append(s.fenceHooks, h)
		added = append(added, h)
	}
	return added
}
