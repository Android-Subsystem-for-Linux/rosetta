//go:build linux || android

package virtgpu

import (
	"errors"
	"sync"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// gemBacking owns the host memfd or kernel dma-buf FD received from Kumquat for one GEM object.
//
// +stateify savable
type gemBacking struct {
	fsutil.MmapFileRefs
	memmap.NoBufferedIOFallback

	size     uint64
	isDmaBuf bool
	mu       sync.Mutex   `state:"nosave"`
	fd       atomic.Int32 `state:"nosave"`
	bytes    []byte       `state:"nosave"`
}

func newGemBacking(fd int, size uint64, isDmaBuf bool) *gemBacking {
	b := &gemBacking{size: size, isDmaBuf: isDmaBuf}
	b.fd.Store(int32(fd))
	b.Closer = b
	return b
}

func (b *gemBacking) Close() error {
	b.mu.Lock()
	fd := int(b.fd.Swap(-1))
	bytes := b.bytes
	b.bytes = nil
	b.mu.Unlock()
	var err error
	if bytes != nil {
		err = errors.Join(err, unix.Munmap(bytes))
	}
	if fd >= 0 {
		err = errors.Join(err, unix.Close(fd))
	}
	return err
}

func (b *gemBacking) MapInternal(fr memmap.FileRange, _ hostarch.AccessType) (safemem.BlockSeq, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	fd := int(b.fd.Load())
	if fd < 0 {
		return safemem.BlockSeq{}, linuxerr.EIO
	}
	if b.bytes == nil {
		aligned, ok := pageRoundUp(b.size)
		if !ok {
			return safemem.BlockSeq{}, linuxerr.ENOMEM
		}
		mapped, err := unix.Mmap(fd, 0, int(aligned), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
		if err != nil {
			return safemem.BlockSeq{}, err
		}
		b.bytes = mapped
	}
	if fr.End > uint64(len(b.bytes)) {
		return safemem.BlockSeq{}, linuxerr.EFAULT
	}
	return safemem.BlockSeqOf(safemem.BlockFromSafeSlice(b.bytes[fr.Start:fr.End])), nil
}

func (b *gemBacking) FD() int { return int(b.fd.Load()) }
func (b *gemBacking) DataFD(memmap.FileRange) (int, error) {
	fd := int(b.fd.Load())
	if fd < 0 {
		return -1, linuxerr.EIO
	}
	return fd, nil
}
func (*gemBacking) MemoryType() hostarch.MemoryType { return hostarch.MemoryTypeWriteBack }

// RequiresSharedMapping forces MAP_SHARED even on read-only mappings because
// Linux's dma_buf_mmap_internal rejects MAP_PRIVATE with EINVAL.
func (b *gemBacking) RequiresSharedMapping() bool { return b.isDmaBuf }

// NoIdleCache immediately retires unmapped kernel dma-buf FDs from the executor
// descriptor table so freed GPU/gralloc memory is not pinned in the LRU cache.
func (b *gemBacking) NoIdleCache() bool { return b.isDmaBuf }

type dmabufFenceHook struct {
	fence *hostFence
	entry waiter.Entry
}

// gemObject is one refcounted virtio-gpu buffer shared across GEM handles,
// exported PRIME dma-buf FDs, and active guest VMA mappings.
//
// +stateify savable
type gemObject struct {
	memmap.MappableNoHugepages

	refs      atomic.Int32 `state:"nosave"`
	resHandle uint32
	size      uint64
	aligned   uint64
	blobMem   uint32
	backing   *gemBacking

	mu             sync.Mutex         `state:"nosave"`
	attachedFences []*hostFence       `state:"nosave"`
	writeFences    []*dmabufFenceHook `state:"nosave"`
	readFences     []*dmabufFenceHook `state:"nosave"`
	wq             waiter.Queue       `state:"nosave"`

	mapsMu   sync.Mutex        `state:"nosave"`
	mappings memmap.MappingSet `state:"nosave"`
}

var (
	_ memmap.Mappable        = (*gemObject)(nil)
	_ memmap.MappingIdentity = (*gemObject)(nil)
)

func (o *gemObject) IncRef()                                         { o.incRef() }
func (o *gemObject) DecRef(context.Context)                          { o.decRef() }
func (*gemObject) MappedName(context.Context) string                 { return "dmabuf" }
func (*gemObject) DeviceID() uint64                                  { return 0 }
func (o *gemObject) InodeID() uint64                                 { return uint64(o.resHandle) }
func (*gemObject) Msync(context.Context, memmap.MappableRange) error { return nil }

func (o *gemObject) AddMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) error {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.AddMapping(ms, ar, offset, writable)
	return nil
}

func (o *gemObject) RemoveMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.RemoveMapping(ms, ar, offset, writable)
}

func (o *gemObject) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return o.AddMapping(ctx, ms, dstAR, offset, writable)
}

func (o *gemObject) InvalidateUnsavable(context.Context) error {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.InvalidateAll(memmap.InvalidateOpts{})
	return nil
}

func (o *gemObject) Translate(_ context.Context, required, optional memmap.MappableRange, _ hostarch.AccessType) ([]memmap.Translation, error) {
	if required.End > o.aligned {
		return nil, &memmap.BusError{Err: linuxerr.EFAULT}
	}
	source := optional.Intersect(memmap.MappableRange{Start: 0, End: o.aligned})
	return []memmap.Translation{{Source: source, File: o.backing, Offset: source.Start, Perms: hostarch.ReadWrite}}, nil
}

func newGemObject(resHandle uint32, size uint64, blobMem uint32, hostFD int, isDmaBuf bool) (*gemObject, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		_ = unix.Close(hostFD)
		return nil, linuxerr.EINVAL
	}
	obj := &gemObject{
		resHandle: resHandle,
		size:      size,
		aligned:   aligned,
		blobMem:   blobMem,
		backing:   newGemBacking(hostFD, size, isDmaBuf),
	}
	obj.refs.Store(1)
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
	o.mu.Unlock()
	for _, f := range attached {
		f.decRef()
	}
	for _, h := range writes {
		h.fence.unregister(&h.entry)
		h.fence.decRef()
	}
	for _, h := range reads {
		h.fence.unregister(&h.entry)
		h.fence.decRef()
	}
	o.backing.MappableRelease()
}

func (o *gemObject) addAttachedFence(f *hostFence) {
	f.incRef()
	o.mu.Lock()
	o.attachedFences = append(o.attachedFences, f)
	o.mu.Unlock()
}

func (o *gemObject) waitAttached(t *kernel.Task, noWait bool) error {
	o.mu.Lock()
	pending := o.attachedFences
	o.attachedFences = nil
	o.mu.Unlock()

	if len(pending) == 0 {
		return nil
	}
	for i, f := range pending {
		if f.isSignaled() {
			f.decRef()
			continue
		}
		if noWait {
			o.mu.Lock()
			o.attachedFences = append(pending[i:], o.attachedFences...)
			o.mu.Unlock()
			return linuxerr.EBUSY
		}
		if err := f.waitTask(t); err != nil {
			o.mu.Lock()
			o.attachedFences = append(pending[i:], o.attachedFences...)
			o.mu.Unlock()
			return err
		}
		f.decRef()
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

func (o *gemObject) importSyncFile(fences []*hostFence, isWrite bool) {
	var added []*dmabufFenceHook
	var dropped []*dmabufFenceHook
	o.mu.Lock()
	o.writeFences, dropped = pruneHooks(o.writeFences, dropped)
	o.readFences, dropped = pruneHooks(o.readFences, dropped)
	for _, f := range fences {
		if f.isSignaled() {
			continue
		}
		f.incRef()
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
		h.fence.unregister(&h.entry)
		h.fence.decRef()
	}
	for _, h := range added {
		h.fence.register(&h.entry)
	}
}

func (o *gemObject) snapshotFences(includeReads bool) []*hostFence {
	o.mu.Lock()
	defer o.mu.Unlock()
	var out []*hostFence
	for _, h := range o.writeFences {
		if !h.fence.isSignaled() {
			out = append(out, h.fence)
		}
	}
	if includeReads {
		for _, h := range o.readFences {
			if !h.fence.isSignaled() {
				out = append(out, h.fence)
			}
		}
	}
	return out
}

func pruneHooks(hooks, dropped []*dmabufFenceHook) (kept, outDropped []*dmabufFenceHook) {
	kept = hooks[:0]
	for _, h := range hooks {
		if h.fence.isSignaled() {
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
	for _, h := range o.writeFences {
		if !h.fence.isSignaled() {
			writeReady = false
			break
		}
	}
	readReady := true
	if mask&waiter.WritableEvents != 0 && writeReady {
		for _, h := range o.readFences {
			if !h.fence.isSignaled() {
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

// ExportHostFD returns the underlying host memfd for cross-boundary SCM_RIGHTS.
// The caller borrows the FD while RightsFiles keeps this FileDescription alive.
func (d *dmabufFD) ExportHostFD() (int, func(bool), error) {
	if d.obj == nil || d.obj.backing == nil {
		return -1, nil, linuxerr.EBADF
	}
	fd := d.obj.backing.FD()
	if fd < 0 {
		return -1, nil, linuxerr.EBADF
	}
	return fd, nil, nil
}

func (d *dmabufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	vd := d.file.VirtualDentry()
	stat, err := vd.Mount().Filesystem().VirtualFilesystem().StatAt(ctx, auth.CredentialsFromContext(ctx), &vfs.PathOperation{Root: vd, Start: vd}, &opts)
	if err == nil {
		stat.Mode = linux.S_IFREG | 0o600
		stat.Size = d.obj.size
		stat.Mask |= linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_SIZE
	}
	return stat, err
}

func (*dmabufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

// Seek implements Linux dma_buf_llseek semantics (SEEK_SET 0 and SEEK_END 0 for size probing).
func (d *dmabufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	if offset != 0 {
		return 0, linuxerr.EINVAL
	}
	switch whence {
	case linux.SEEK_SET:
		return 0, nil
	case linux.SEEK_END:
		return int64(d.obj.size), nil
	default:
		return 0, linuxerr.EINVAL
	}
}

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
	if opts.Length == 0 || opts.Offset >= d.obj.aligned || opts.Length > d.obj.aligned-opts.Offset {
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
	case dmaBufIoctlSync:
		var buf [8]byte
		if err := copyInStruct(ctx, io, args[2].Pointer(), buf[:], 8); err != nil {
			return 0, err
		}
		flags := u64At(buf[:], 0)
		if flags&^uint64(dmaBufSyncValidMask) != 0 {
			return 0, linuxerr.EINVAL
		}
		if d.obj != nil && d.obj.backing != nil && d.obj.backing.isDmaBuf {
			fd := d.obj.backing.FD()
			if fd < 0 {
				return 0, linuxerr.EBADF
			}
			syncArg := flags
			for {
				_, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd), uintptr(dmaBufIoctlSync), uintptr(unsafe.Pointer(&syncArg)))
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
	case dmaBufSetNameA, dmaBufSetNameB:
		return 0, nil
	case dmaBufIoctlImportSyncFile:
		return 0, d.ioctlImportSyncFile(t, io, args[2].Pointer())
	case dmaBufIoctlExportSyncFile:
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
	if flags == 0 || flags&^uint32(dmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fdNum := int32(u32At(buf[:], 4))
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EINVAL
	}
	defer file.DecRef(t)
	sf, ok := file.Impl().(*syncFileFD)
	if !ok {
		return linuxerr.EINVAL
	}
	d.obj.importSyncFile(sf.fences, flags&dmaBufSyncWrite != 0)
	return nil
}

func (d *dmabufFD) ioctlExportSyncFile(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [8]byte
	if err := copyInStruct(t, io, addr, buf[:], 8); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	if flags == 0 || flags&^uint32(dmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fences := d.obj.snapshotFences(flags&dmaBufSyncWrite != 0)
	desc, err := newSyncFileFD(t, "dmabuf", fences)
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
