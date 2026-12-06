//go:build linux || android

package v4l2

import (
	"errors"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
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

// memfdBacking owns one host memfd backing a V4L2 MMAP slot or exported dma-buf.
//
// +stateify savable
type memfdBacking struct {
	fsutil.MmapFileRefs
	memmap.NoBufferedIOFallback

	size  uint64
	mu    sync.Mutex   `state:"nosave"`
	fd    atomic.Int32 `state:"nosave"`
	bytes []byte       `state:"nosave"`
}

func newMemfdBacking(fd int, size uint64) *memfdBacking {
	b := &memfdBacking{size: size}
	b.fd.Store(int32(fd))
	b.Closer = b
	return b
}

func createMemfdBacking(name string, size uint64) (*memfdBacking, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	fd, err := unix.MemfdCreate(name, unix.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	if err := unix.Ftruncate(fd, int64(aligned)); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return newMemfdBacking(fd, aligned), nil
}

func (b *memfdBacking) Close() error {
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

func (b *memfdBacking) MapInternal(fr memmap.FileRange, _ hostarch.AccessType) (safemem.BlockSeq, error) {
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

func (b *memfdBacking) FD() int { return int(b.fd.Load()) }
func (b *memfdBacking) DataFD(memmap.FileRange) (int, error) {
	fd := int(b.fd.Load())
	if fd < 0 {
		return -1, linuxerr.EIO
	}
	return fd, nil
}
func (*memfdBacking) MemoryType() hostarch.MemoryType { return hostarch.MemoryTypeWriteBack }

// mmapObject exposes a memfdBacking as a gVisor memmap.Mappable + MappingIdentity.
//
// +stateify savable
type mmapObject struct {
	memmap.MappableNoHugepages

	refs    atomic.Int32 `state:"nosave"`
	inodeID uint64
	size    uint64
	aligned uint64
	backing *memfdBacking

	mapsMu   sync.Mutex        `state:"nosave"`
	mappings memmap.MappingSet `state:"nosave"`
}

var (
	_ memmap.Mappable        = (*mmapObject)(nil)
	_ memmap.MappingIdentity = (*mmapObject)(nil)
)

func newMmapObject(inodeID, size uint64, backing *memfdBacking) (*mmapObject, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	obj := &mmapObject{
		inodeID: inodeID,
		size:    size,
		aligned: aligned,
		backing: backing,
	}
	obj.refs.Store(1)
	return obj, nil
}

func (o *mmapObject) IncRef() { o.refs.Add(1) }
func (o *mmapObject) DecRef(context.Context) {
	if o.refs.Add(-1) == 0 && o.backing != nil {
		_ = o.backing.Close()
	}
}
func (*mmapObject) MappedName(context.Context) string                 { return "v4l2-buffer" }
func (*mmapObject) DeviceID() uint64                                  { return 0 }
func (o *mmapObject) InodeID() uint64                                 { return o.inodeID }
func (*mmapObject) Msync(context.Context, memmap.MappableRange) error { return nil }

func (o *mmapObject) AddMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) error {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.AddMapping(ms, ar, offset, writable)
	return nil
}

func (o *mmapObject) RemoveMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.RemoveMapping(ms, ar, offset, writable)
}

func (o *mmapObject) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return o.AddMapping(ctx, ms, dstAR, offset, writable)
}

func (o *mmapObject) InvalidateUnsavable(context.Context) error {
	o.mapsMu.Lock()
	defer o.mapsMu.Unlock()
	o.mappings.InvalidateAll(memmap.InvalidateOpts{})
	return nil
}

func (o *mmapObject) Translate(_ context.Context, required, optional memmap.MappableRange, _ hostarch.AccessType) ([]memmap.Translation, error) {
	if required.End > o.aligned {
		return nil, &memmap.BusError{Err: linuxerr.EFAULT}
	}
	source := optional.Intersect(memmap.MappableRange{Start: 0, End: o.aligned})
	return []memmap.Translation{{Source: source, File: o.backing, Offset: source.Start, Perms: hostarch.ReadWrite}}, nil
}

// videoDmaBufFD implements a Linux dma-buf guest FD exported by VIDIOC_EXPBUF.
// ExportHostFD always returns the VideoFrameStore token FD so Wayland
// zwp_linux_dmabuf_v1 resolves the zero-copy AHardwareBuffer on the host.
//
// +stateify savable
type videoDmaBufFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	file vfs.FileDescription

	tokenFD     int          `state:"nosave"`
	fenceFD     int          `state:"nosave"`
	frameHandle uint32       `state:"nosave"`
	size        uint64       `state:"nosave"`
	cpuReady    bool         `state:"nosave"`
	client      *videoClient `state:"nosave"`

	mu          sync.Mutex  `state:"nosave"`
	cpuMmapObj  *mmapObject `state:"nosave"`
	fallbackObj *mmapObject `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*videoDmaBufFD)(nil)

func newVideoDmaBufFD(
	t *kernel.Task,
	openFlags uint32,
	tokenFD int,
	fenceFD int,
	frameHandle uint32,
	size uint64,
	cpuReady bool,
	client *videoClient,
	fallbackObj *mmapObject,
) (*vfs.FileDescription, error) {
	if fallbackObj != nil {
		fallbackObj.IncRef()
	}
	d := &videoDmaBufFD{
		tokenFD:     tokenFD,
		fenceFD:     fenceFD,
		frameHandle: frameHandle,
		size:        size,
		cpuReady:    cpuReady,
		client:      client,
		fallbackObj: fallbackObj,
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("dmabuf")
	defer vd.DecRef(t)
	if err := d.file.Init(d, openFlags, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		d.Release(t)
		return nil, err
	}
	return &d.file, nil
}

func (d *videoDmaBufFD) Release(ctx context.Context) {
	d.mu.Lock()
	tokenFD := d.tokenFD
	fenceFD := d.fenceFD
	cpuObj := d.cpuMmapObj
	fbObj := d.fallbackObj
	d.tokenFD = -1
	d.fenceFD = -1
	d.cpuMmapObj = nil
	d.fallbackObj = nil
	d.mu.Unlock()

	if cpuObj != nil {
		cpuObj.DecRef(ctx)
	}
	if fbObj != nil {
		fbObj.DecRef(ctx)
	}
	if fenceFD >= 0 {
		_ = unix.Close(fenceFD)
	}
	if tokenFD >= 0 {
		_ = unix.Close(tokenFD)
	}
}

// ExportHostFD returns the host token memfd for cross-boundary SCM_RIGHTS so
// WaylandServer resolves the zero-copy AHardwareBuffer handle in GpuRegistry.
func (d *videoDmaBufFD) ExportHostFD() (int, func(bool), error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.tokenFD >= 0 {
		return d.tokenFD, nil, nil
	}
	if d.fallbackObj != nil && d.fallbackObj.backing != nil {
		fd := d.fallbackObj.backing.FD()
		if fd >= 0 {
			return fd, nil, nil
		}
	}
	return -1, nil, linuxerr.EBADF
}

func (d *videoDmaBufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	vd := d.file.VirtualDentry()
	stat, err := vd.Mount().Filesystem().VirtualFilesystem().StatAt(ctx, auth.CredentialsFromContext(ctx), &vfs.PathOperation{Root: vd, Start: vd}, &opts)
	if err == nil {
		stat.Mode = linux.S_IFREG | 0o600
		stat.Size = d.size
		stat.Mask |= linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_SIZE
	}
	return stat, err
}

func (*videoDmaBufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

func (d *videoDmaBufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	if offset != 0 {
		return 0, linuxerr.EINVAL
	}
	switch whence {
	case linux.SEEK_SET:
		return 0, nil
	case linux.SEEK_END:
		return int64(d.size), nil
	default:
		return 0, linuxerr.EINVAL
	}
}

func (d *videoDmaBufFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	obj, err := d.ensureCPUMmapObject()
	if err != nil {
		return err
	}
	if opts.Length == 0 || opts.Offset >= obj.aligned || opts.Length > obj.aligned-opts.Offset {
		return linuxerr.EINVAL
	}
	obj.IncRef()
	opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
	opts.Mappable = obj
	opts.MappingIdentity = obj
	return nil
}

func (d *videoDmaBufFD) ensureCPUMmapObject() (*mmapObject, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.cpuMmapObj != nil {
		return d.cpuMmapObj, nil
	}
	if d.cpuReady && d.fallbackObj != nil {
		return d.fallbackObj, nil
	}
	if d.frameHandle != 0 && d.client != nil && d.size > 0 {
		backing, err := createMemfdBacking("asl-video-readback", d.size)
		if err != nil {
			return nil, err
		}
		if err := d.client.readFrame(d.frameHandle, backing.FD()); err != nil {
			_ = backing.Close()
			return nil, err
		}
		obj, err := newMmapObject(uint64(d.frameHandle), d.size, backing)
		if err != nil {
			_ = backing.Close()
			return nil, err
		}
		d.cpuMmapObj = obj
		return obj, nil
	}
	if d.fallbackObj != nil {
		return d.fallbackObj, nil
	}
	return nil, linuxerr.ENODEV
}

func (d *videoDmaBufFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case dmaBufIoctlSync:
		var buf [8]byte
		if err := copyInStruct(ctx, io, args[2].Pointer(), buf[:]); err != nil {
			return 0, err
		}
		if u64At(buf[:], 0)&^uint64(dmaBufSyncValidMask) != 0 {
			return 0, linuxerr.EINVAL
		}
		return 0, nil
	case dmaBufSetNameA, dmaBufSetNameB:
		return 0, nil
	case dmaBufIoctlExportSyncFile:
		return 0, d.ioctlExportSyncFile(t, io, args[2].Pointer())
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (d *videoDmaBufFD) ioctlExportSyncFile(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [8]byte
	if err := copyInStruct(t, io, addr, buf[:]); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	if flags == 0 || flags&^uint32(dmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	d.mu.Lock()
	srcFence := d.fenceFD
	d.mu.Unlock()
	dupFence := -1
	if srcFence >= 0 {
		var err error
		dupFence, err = unix.FcntlInt(uintptr(srcFence), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			return err
		}
	}
	desc, err := newVideoSyncFileFD(t, dupFence)
	if err != nil {
		if dupFence >= 0 {
			_ = unix.Close(dupFence)
		}
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	put32(buf[:], 4, uint32(num))
	if err := copyOutStruct(t, io, addr, buf[:]); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

// videoSyncFileFD wraps a single host acquire sync_file FD (or an already-signaled
// fence when hostFD < 0) as a Linux sync_file guest FD.
//
// +stateify savable
type videoSyncFileFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	mu     sync.Mutex   `state:"nosave"`
	hostFD int          `state:"nosave"`
	wq     waiter.Queue `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*videoSyncFileFD)(nil)

func newVideoSyncFileFD(t *kernel.Task, hostFD int) (*vfs.FileDescription, error) {
	sf := &videoSyncFileFD{hostFD: hostFD}
	if hostFD >= 0 {
		if err := fdnotifier.AddFD(int32(hostFD), &sf.wq); err != nil {
			return nil, err
		}
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("sync_file")
	defer vd.DecRef(t)
	if err := sf.file.Init(sf, linux.O_RDONLY, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		if hostFD >= 0 {
			fdnotifier.RemoveFD(int32(hostFD))
		}
		return nil, err
	}
	return &sf.file, nil
}

func (sf *videoSyncFileFD) Release(context.Context) {
	sf.mu.Lock()
	fd := sf.hostFD
	sf.hostFD = -1
	sf.mu.Unlock()
	if fd >= 0 {
		fdnotifier.RemoveFD(int32(fd))
		_ = unix.Close(fd)
	}
}

func (sf *videoSyncFileFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	sf.mu.Lock()
	fd := sf.hostFD
	sf.mu.Unlock()
	if fd < 0 {
		return waiter.ReadableEvents & mask
	}
	pfd := [1]unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	if n, err := unix.Poll(pfd[:], 0); err == nil && n > 0 && pfd[0].Revents&(unix.POLLIN|unix.POLLERR|unix.POLLHUP) != 0 {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (sf *videoSyncFileFD) EventRegister(e *waiter.Entry) error {
	sf.wq.EventRegister(e)
	sf.mu.Lock()
	fd := sf.hostFD
	sf.mu.Unlock()
	if fd >= 0 {
		_ = fdnotifier.UpdateFD(int32(fd))
	} else {
		sf.wq.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (sf *videoSyncFileFD) EventUnregister(e *waiter.Entry) {
	sf.wq.EventUnregister(e)
}

func (sf *videoSyncFileFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	if args[1].Uint() != syncIocFileInfo {
		return 0, linuxerr.ENOTTY
	}
	var info [sizeSyncFileInfo]byte
	if err := copyInStruct(ctx, io, args[2].Pointer(), info[:]); err != nil {
		return 0, err
	}
	signaled := sf.Readiness(waiter.ReadableEvents) != 0
	copy(info[0:32], "asl-video")
	if signaled {
		put32(info[:], 32, 1)
	}
	numFences := u32At(info[:], 40)
	if numFences == 0 {
		put32(info[:], 40, 1)
		return 0, copyOutStruct(ctx, io, args[2].Pointer(), info[:])
	}
	fencePtr := hostarch.Addr(u64At(info[:], 48))
	var fence [sizeSyncFenceInfo]byte
	copy(fence[0:32], "asl-video")
	copy(fence[32:64], "mediacodec")
	if signaled {
		put32(fence[:], 64, 1)
	}
	if err := copyOutStruct(ctx, io, fencePtr, fence[:]); err != nil {
		return 0, err
	}
	put32(info[:], 40, 1)
	return 0, copyOutStruct(ctx, io, args[2].Pointer(), info[:])
}
