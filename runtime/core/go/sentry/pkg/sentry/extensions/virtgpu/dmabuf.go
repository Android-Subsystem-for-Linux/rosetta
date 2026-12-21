//go:build linux || android

package virtgpu

import (
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// dmabufFD implements a Linux PRIME dma-buf guest FD sharing a gemObject across
// guest processes over Unix socket SCM_RIGHTS and exporting 3D ColorBuffers or
// dumb memfds to cross-process consumers (such as /dev/video33).
//
// +stateify savable
type dmabufFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *Device    `state:"nosave"`
	obj *gemObject `state:"nosave"`
}

var (
	_ vfs.FileDescriptionImpl     = (*dmabufFD)(nil)
	_ hostdev.GpuExportableDmaBuf = (*dmabufFD)(nil)
)

func newDmabufFD(t *kernel.Task, dev *Device, obj *gemObject, openFlags uint32) (*vfs.FileDescription, error) {
	obj.incRef()
	d := &dmabufFD{dev: dev, obj: obj}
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

// ExportHostFD exposes the underlying host memfd/dma-buf descriptor for
// outgoing SCM_RIGHTS bridging over host Unix sockets.
func (d *dmabufFD) ExportHostFD() (int, func(bool), error) {
	if d.obj == nil || d.obj.Backing == nil {
		return -1, nil, linuxerr.EOPNOTSUPP
	}
	fd := d.obj.Backing.FD()
	if fd < 0 {
		return -1, nil, linuxerr.EOPNOTSUPP
	}
	return fd, nil, nil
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
		if err := hostdev.CopyInStruct(ctx, io, args[2].Pointer(), buf[:], 8); err != nil {
			return 0, err
		}
		flags := hostdev.U64At(buf[:], 0)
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
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], 8); err != nil {
		return err
	}
	flags := hostdev.U32At(buf[:], 0)
	if flags == 0 || flags&^uint32(hostdev.DmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fdNum := int32(hostdev.U32At(buf[:], 4))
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
	return hostdev.InstallExportedSyncFile(t, io, addr, "dmabuf", "virtio_gpu", func(flags uint32) ([]*hostdev.HostFence, error) {
		return d.obj.snapshotFences(flags&hostdev.DmaBufSyncWrite != 0), nil
	})
}

func (d *dmabufFD) CPUMemfdBacking() (int, uint64, func(), bool) {
	if d.obj == nil || d.obj.kind != gemKindDumb || d.obj.Backing == nil {
		return -1, 0, nil, false
	}
	fd := d.obj.Backing.FD()
	if fd < 0 {
		return -1, 0, nil, false
	}
	obj := d.obj
	obj.incRef()
	return fd, obj.size, func() { obj.decRef() }, true
}

func (d *dmabufFD) ProducerKey() string {
	if d.dev == nil {
		return ""
	}
	return d.dev.displayPeerKey()
}

func (d *dmabufFD) SnapshotImplicitWriteFenceFD() (int, error) {
	if d.obj == nil {
		return -1, nil
	}
	fences := d.obj.snapshotImplicitWriteFences()
	if len(fences) == 0 {
		return -1, nil
	}
	defer func() {
		for _, f := range fences {
			f.DecRef()
		}
	}()
	var pending []*hostdev.HostFence
	for _, f := range fences {
		if f != nil && !f.IsSignaled() {
			pending = append(pending, f)
		}
	}
	if len(pending) == 0 {
		return -1, nil
	}
	if fd, ok := mergeSyncFileFDs(pending); ok {
		return fd, nil
	}
	var cancel <-chan struct{}
	if d.dev != nil {
		cancel = d.dev.done
	}
	efd, finish, err := hostdev.ExportFencesHostFD(pending, false, cancel)
	if err != nil {
		return -1, err
	}
	if efd < 0 {
		return -1, nil
	}
	dupFD, dupErr := unix.FcntlInt(uintptr(efd), unix.F_DUPFD_CLOEXEC, 0)
	finish(dupErr == nil)
	if dupErr != nil {
		return -1, dupErr
	}
	return dupFD, nil
}

func (d *dmabufFD) ImportReadReleaseFenceFD(fd int) error {
	if fd < 0 {
		return nil
	}
	if d.obj == nil {
		_ = unix.Close(fd)
		return linuxerr.EINVAL
	}
	hf, err := hostdev.NewHostFence(fd)
	if err != nil {
		return err
	}
	d.obj.importSyncFile([]*hostdev.HostFence{hf}, false)
	hf.DecRef()
	return nil
}

func (d *dmabufFD) AttachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	if d.dev == nil || d.dev.kms == nil {
		return 0, linuxerr.ENODEV
	}
	host := d.dev.kms.hostClient()
	if host == nil {
		return 0, linuxerr.ENODEV
	}
	return host.attachAhbConsumer(ctrlFD, sideFD)
}

func (d *dmabufFD) ExportToAhbPeer(peerID uint64, acquireFenceFD int) (hostdev.AhbLease, error) {
	if d.obj == nil || d.obj.kind != gemKindVirtgpu || d.obj.resHandle == 0 {
		return hostdev.AhbLease{}, linuxerr.EINVAL
	}
	if d.dev == nil || d.dev.kms == nil {
		return hostdev.AhbLease{}, linuxerr.ENODEV
	}
	host := d.dev.kms.hostClient()
	if host == nil {
		return hostdev.AhbLease{}, linuxerr.ENODEV
	}
	return host.exportColorBufferAhb(d.obj.resHandle, peerID, acquireFenceFD)
}

func mergeSyncFileFDs(pending []*hostdev.HostFence) (int, bool) {
	raw0 := pending[0].HostFDValue()
	if raw0 < 0 {
		return -1, false
	}
	curFD, err := unix.FcntlInt(uintptr(raw0), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return -1, false
	}
	for _, f := range pending[1:] {
		nextRaw := f.HostFDValue()
		if nextRaw < 0 {
			_ = unix.Close(curFD)
			return -1, false
		}
		mergedFD, ok := syncIocMergeFD(curFD, nextRaw)
		_ = unix.Close(curFD)
		if !ok {
			return -1, false
		}
		curFD = mergedFD
	}
	return curFD, true
}

func syncIocMergeFD(fd1, fd2 int) (int, bool) {
	var data [48]byte
	copy(data[:32], "asl-gpu-exp")
	hostdev.Put32(data[:], 32, uint32(int32(fd2)))
	hostdev.Put32(data[:], 36, ^uint32(0))
	for {
		_, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd1), uintptr(hostdev.SyncIocMerge), uintptr(unsafe.Pointer(&data[0])))
		if errno == unix.EINTR {
			continue
		}
		if errno != 0 {
			return -1, false
		}
		merged := int(int32(hostdev.U32At(data[:], 36)))
		if merged < 0 {
			return -1, false
		}
		unix.CloseOnExec(merged)
		return merged, true
	}
}
