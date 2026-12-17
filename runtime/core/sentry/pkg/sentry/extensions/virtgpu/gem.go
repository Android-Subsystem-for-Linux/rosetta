//go:build linux || android

package virtgpu

import (
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type dmabufFenceHook struct {
	fence *hostdev.HostFence
	entry waiter.Entry
}

type asgWakeChannel struct {
	fd       int
	rawQ     waiter.Queue
	rawEntry waiter.Entry
	wq       waiter.Queue
}

type asgWakeCB struct {
	ch *asgWakeChannel
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT acquire gemObject.mu
// or call back into fdnotifier.
func (cb asgWakeCB) NotifyEvent(waiter.EventMask) {
	cb.ch.wq.Notify(waiter.ReadableEvents)
}

func newAsgWakeChannel(fd int) (*asgWakeChannel, error) {
	ch := &asgWakeChannel{fd: fd}
	ch.rawEntry.Init(asgWakeCB{ch: ch}, waiter.ReadableEvents)
	ch.rawQ.EventRegister(&ch.rawEntry)
	if err := fdnotifier.AddFD(int32(fd), &ch.rawQ); err != nil {
		ch.rawQ.EventUnregister(&ch.rawEntry)
		_ = unix.Close(fd)
		return nil, err
	}
	return ch, nil
}

func (ch *asgWakeChannel) close() {
	ch.rawQ.EventUnregister(&ch.rawEntry)
	fdnotifier.RemoveFD(int32(ch.fd))
	_ = unix.Close(ch.fd)
}

type gemKind uint8

const (
	gemKindVirtgpu gemKind = iota
	gemKindDumb
	gemKindExternal
)

// gemObject is one refcounted buffer shared across GEM handles, KMS
// framebuffers, exported PRIME dma-buf FDs, and active guest VMA mappings.
//
// +stateify savable
type gemObject struct {
	hostdev.MappableBase

	refs            atomic.Int32 `state:"nosave"`
	kind            gemKind
	resHandle       uint32
	size            uint64
	blobMem         uint32
	externalRelease func() `state:"nosave"`

	mu             sync.Mutex         `state:"nosave"`
	attachedFences []*dmabufFenceHook `state:"nosave"`
	writeFences    []*dmabufFenceHook `state:"nosave"`
	readFences     []*dmabufFenceHook `state:"nosave"`
	wq             waiter.Queue       `state:"nosave"`
	asgWake        *asgWakeChannel    `state:"nosave"`
}

var (
	_ memmap.Mappable        = (*gemObject)(nil)
	_ memmap.MappingIdentity = (*gemObject)(nil)
)

func (o *gemObject) IncRef()                         { o.incRef() }
func (o *gemObject) DecRef(context.Context)          { o.decRef() }
func (*gemObject) MappedName(context.Context) string { return "dmabuf" }
func (o *gemObject) InodeID() uint64                 { return uint64(o.resHandle) }

func newGemObject(resHandle uint32, size uint64, blobMem uint32, hostFD int, isDmaBuf bool) (*gemObject, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		_ = unix.Close(hostFD)
		return nil, linuxerr.EINVAL
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: hostdev.NewFDBacking(hostFD, size, isDmaBuf),
		},
		kind:      gemKindVirtgpu,
		resHandle: resHandle,
		size:      size,
		blobMem:   blobMem,
	}
	obj.refs.Store(1)
	return obj, nil
}

func newDumbGemObject(size uint64) (*gemObject, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	backing, err := hostdev.CreateMemfdBacking("asl-kms-dumb", aligned)
	if err != nil {
		return nil, err
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: backing,
		},
		kind: gemKindDumb,
		size: aligned,
	}
	obj.refs.Store(1)
	return obj, nil
}

func newExternalGemObject(ext hostdev.ExternalDmaBuf) (*gemObject, error) {
	size := ext.ExternalSize()
	aligned, ok := pageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	acquireFD, err := ext.DupAcquireFenceFD()
	if err != nil {
		return nil, err
	}
	var initFence *hostdev.HostFence
	if acquireFD >= 0 {
		initFence, err = hostdev.NewHostFence(acquireFD)
		if err != nil {
			return nil, err
		}
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
		},
		kind:            gemKindExternal,
		resHandle:       ext.ExternalResHandle(),
		size:            size,
		externalRelease: ext.RetainBacking(),
	}
	obj.refs.Store(1)
	if initFence != nil {
		obj.importSyncFile([]*hostdev.HostFence{initFence}, true)
		initFence.DecRef()
	}
	return obj, nil
}

func (o *gemObject) incRef() {
	o.refs.Add(1)
}

func (o *gemObject) decRef() {
	if o.refs.Add(-1) != 0 {
		return
	}
	o.mu.Lock()
	attached := o.attachedFences
	o.attachedFences = nil
	writes := o.writeFences
	o.writeFences = nil
	reads := o.readFences
	o.readFences = nil
	extRel := o.externalRelease
	o.externalRelease = nil
	asgWake := o.asgWake
	o.asgWake = nil
	o.mu.Unlock()
	if asgWake != nil {
		asgWake.close()
	}
	for _, h := range attached {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	for _, h := range writes {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	for _, h := range reads {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	if o.Backing != nil {
		o.Backing.MappableRelease()
	}
	if extRel != nil {
		extRel()
	}
}

func (o *gemObject) attachAsgWake(wakeFD int) error {
	ch, err := newAsgWakeChannel(wakeFD)
	if err != nil {
		return err
	}
	o.mu.Lock()
	if o.asgWake != nil {
		o.mu.Unlock()
		ch.close()
		return linuxerr.EEXIST
	}
	o.asgWake = ch
	o.mu.Unlock()
	return nil
}

func (o *gemObject) waitAsgWake(t *kernel.Task, done <-chan struct{}) error {
	o.mu.Lock()
	ch := o.asgWake
	o.mu.Unlock()
	if ch == nil {
		return linuxerr.ENODEV
	}
	var drain [8]byte
	if _, err := unix.Read(ch.fd, drain[:]); err == nil {
		return nil
	} else if err != unix.EAGAIN && err != unix.EWOULDBLOCK && err != unix.EINTR {
		return err
	}
	w, waitCh := waiter.NewChannelEntry(waiter.ReadableEvents)
	ch.wq.EventRegister(&w)
	defer ch.wq.EventUnregister(&w)
	for {
		if _, err := unix.Read(ch.fd, drain[:]); err == nil {
			return nil
		} else if err != unix.EAGAIN && err != unix.EWOULDBLOCK && err != unix.EINTR {
			return err
		}
		select {
		case <-done:
			return linuxerr.EIO
		default:
		}
		if err := t.Block(waitCh); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}

func (o *gemObject) addAttachedFence(f *hostdev.HostFence) {
	if f.IsSignaled() {
		return
	}
	f.IncRef()
	h := &dmabufFenceHook{fence: f}
	h.entry.Init(dmabufNotify{obj: o}, waiter.ReadableEvents)
	var dropped []*dmabufFenceHook
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	o.attachedFences = append(o.attachedFences, h)
	o.mu.Unlock()
	for _, old := range dropped {
		old.fence.Unregister(&old.entry)
		old.fence.DecRef()
	}
	h.fence.Register(&h.entry)
}

func (o *gemObject) waitAttached(t *kernel.Task, noWait bool) error {
	var pending []*hostdev.HostFence
	var dropped []*dmabufFenceHook
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	for _, h := range o.attachedFences {
		h.fence.IncRef()
		pending = append(pending, h.fence)
	}
	o.mu.Unlock()
	for _, h := range dropped {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	if len(pending) == 0 {
		return nil
	}
	if noWait {
		for _, f := range pending {
			f.DecRef()
		}
		return linuxerr.EBUSY
	}
	var waitErr error
	for _, f := range pending {
		if waitErr == nil && !f.IsSignaled() {
			waitErr = f.WaitTask(t)
		}
		f.DecRef()
	}
	if waitErr != nil {
		return waitErr
	}
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, nil)
	o.mu.Unlock()
	for _, h := range dropped {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	return nil
}

type dmabufNotify struct {
	obj *gemObject
}

func (cb dmabufNotify) NotifyEvent(waiter.EventMask) {
	mask := cb.obj.dmabufReadiness(waiter.ReadableEvents | waiter.WritableEvents)
	if mask != 0 {
		cb.obj.wq.Notify(mask)
	}
}

func (o *gemObject) importSyncFile(fences []*hostdev.HostFence, isWrite bool) {
	var added []*dmabufFenceHook
	var dropped []*dmabufFenceHook
	o.mu.Lock()
	o.writeFences, dropped = pruneHooks(o.writeFences, dropped)
	o.readFences, dropped = pruneHooks(o.readFences, dropped)
	for _, f := range fences {
		if f.IsSignaled() {
			continue
		}
		f.IncRef()
		h := &dmabufFenceHook{fence: f}
		h.entry.Init(dmabufNotify{obj: o}, waiter.ReadableEvents)
		if isWrite {
			o.writeFences = append(o.writeFences, h)
		} else {
			o.readFences = append(o.readFences, h)
		}
		added = append(added, h)
	}
	o.mu.Unlock()
	for _, h := range dropped {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	for _, h := range added {
		h.fence.Register(&h.entry)
	}
}

func (o *gemObject) snapshotFences(includeReads bool) []*hostdev.HostFence {
	o.mu.Lock()
	var out []*hostdev.HostFence
	var dropped []*dmabufFenceHook
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	for _, h := range o.attachedFences {
		h.fence.IncRef()
		out = append(out, h.fence)
	}
	for _, h := range o.writeFences {
		if !h.fence.IsSignaled() {
			h.fence.IncRef()
			out = append(out, h.fence)
		}
	}
	if includeReads {
		for _, h := range o.readFences {
			if !h.fence.IsSignaled() {
				h.fence.IncRef()
				out = append(out, h.fence)
			}
		}
	}
	o.mu.Unlock()
	for _, h := range dropped {
		h.fence.Unregister(&h.entry)
		h.fence.DecRef()
	}
	return out
}

// snapshotImplicitWriteFences returns refcounted references to all unsignaled
// write/execbuffer fences attached to o so KMS scanout waits for rendering or
// video decode even when userspace omits explicit IN_FENCE_FD.
func (o *gemObject) snapshotImplicitWriteFences() []*hostdev.HostFence {
	return o.snapshotFences(false)
}

func pruneHooks(hooks, dropped []*dmabufFenceHook) (kept, outDropped []*dmabufFenceHook) {
	kept = hooks[:0]
	for _, h := range hooks {
		if h.fence.IsSignaled() {
			dropped = append(dropped, h)
			continue
		}
		kept = append(kept, h)
	}
	return kept, dropped
}

func (o *gemObject) dmabufReadiness(mask waiter.EventMask) waiter.EventMask {
	o.mu.Lock()
	writeReady := true
	for _, h := range o.attachedFences {
		if !h.fence.IsSignaled() {
			writeReady = false
			break
		}
	}
	if writeReady {
		for _, h := range o.writeFences {
			if !h.fence.IsSignaled() {
				writeReady = false
				break
			}
		}
	}
	readReady := true
	if mask&waiter.WritableEvents != 0 && writeReady {
		for _, h := range o.readFences {
			if !h.fence.IsSignaled() {
				readReady = false
				break
			}
		}
	}
	o.mu.Unlock()

	var ready waiter.EventMask
	if writeReady {
		ready |= waiter.ReadableEvents
		if readReady {
			ready |= waiter.WritableEvents
		}
	}
	return ready & mask
}

// dmabufFD implements a Linux PRIME dma-buf guest FD sharing a gemObject across
// guest processes over Unix socket SCM_RIGHTS.
//
// +stateify savable
type dmabufFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	file vfs.FileDescription

	obj *gemObject `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*dmabufFD)(nil)

func newDmabufFD(t *kernel.Task, obj *gemObject, openFlags uint32) (*vfs.FileDescription, error) {
	obj.incRef()
	d := &dmabufFD{obj: obj}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("dmabuf")
	defer vd.DecRef(t)
	if err := d.file.Init(d, openFlags, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		obj.decRef()
		return nil, err
	}
	return &d.file, nil
}

func (d *dmabufFD) Release(context.Context) {
	if d.obj != nil {
		d.obj.decRef()
		d.obj = nil
	}
}

func (d *dmabufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	return hostdev.StatDmaBuf(ctx, &d.file, d.obj.size, opts)
}

func (*dmabufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

// Seek implements Linux dma_buf_llseek semantics (SEEK_SET 0 and SEEK_END 0 for size probing).
func (d *dmabufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	return hostdev.SeekDmaBuf(d.obj.size, offset, whence)
}

func (*dmabufFD) Epollable() bool { return true }

func (d *dmabufFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	return d.obj.dmabufReadiness(mask)
}

func (d *dmabufFD) EventRegister(e *waiter.Entry) error {
	d.obj.wq.EventRegister(e)
	if ready := d.obj.dmabufReadiness(e.Mask()); ready != 0 {
		d.obj.wq.Notify(ready)
	}
	return nil
}

func (d *dmabufFD) EventUnregister(e *waiter.Entry) {
	d.obj.wq.EventUnregister(e)
}

func (d *dmabufFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	if d.obj.Backing == nil {
		return linuxerr.ENODEV
	}
	if opts.Length == 0 || opts.Offset >= d.obj.Aligned || opts.Length > d.obj.Aligned-opts.Offset {
		return linuxerr.EINVAL
	}
	d.obj.incRef()
	opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
	opts.Mappable = d.obj
	opts.MappingIdentity = d.obj
	return nil
}

func (d *dmabufFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case hostdev.DmaBufIoctlSync:
		var buf [8]byte
		if err := copyInStruct(ctx, io, args[2].Pointer(), buf[:], 8); err != nil {
			return 0, err
		}
		flags := u64At(buf[:], 0)
		if flags&^uint64(hostdev.DmaBufSyncValidMask) != 0 {
			return 0, linuxerr.EINVAL
		}
		if d.obj != nil && d.obj.Backing != nil && d.obj.Backing.IsDmaBuf() {
			fd := d.obj.Backing.FD()
			if fd < 0 {
				return 0, linuxerr.EBADF
			}
			syncArg := flags
			for {
				_, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd), uintptr(hostdev.DmaBufIoctlSync), uintptr(unsafe.Pointer(&syncArg)))
				if errno == unix.EINTR {
					continue
				}
				if errno != 0 {
					return 0, errno
				}
				break
			}
		}
		return 0, nil
	case hostdev.DmaBufSetNameA, hostdev.DmaBufSetNameB:
		return 0, nil
	case hostdev.DmaBufIoctlImportSyncFile:
		return 0, d.ioctlImportSyncFile(t, io, args[2].Pointer())
	case hostdev.DmaBufIoctlExportSyncFile:
		return 0, d.ioctlExportSyncFile(t, io, args[2].Pointer())
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (d *dmabufFD) ioctlImportSyncFile(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [8]byte
	if err := copyInStruct(t, io, addr, buf[:], 8); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	if flags == 0 || flags&^uint32(hostdev.DmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fdNum := int32(u32At(buf[:], 4))
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EINVAL
	}
	defer file.DecRef(t)
	sf, ok := file.Impl().(*hostdev.SyncFileFD)
	if !ok {
		return linuxerr.EINVAL
	}
	d.obj.importSyncFile(sf.Fences(), flags&hostdev.DmaBufSyncWrite != 0)
	return nil
}

func (d *dmabufFD) ioctlExportSyncFile(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [8]byte
	if err := copyInStruct(t, io, addr, buf[:], 8); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	if flags == 0 || flags&^uint32(hostdev.DmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fences := d.obj.snapshotFences(flags&hostdev.DmaBufSyncWrite != 0)
	desc, err := hostdev.NewSyncFileFD(t, "dmabuf", "virtio_gpu", fences)
	for _, f := range fences {
		f.DecRef()
	}
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	put32(buf[:], 4, uint32(num))
	if err := copyOutStruct(t, io, addr, buf[:], 8); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}
