//go:build linux || android

package v4l2

import (
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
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
)

// mmapObject exposes a hostdev.FDBacking as a gVisor memmap.Mappable + MappingIdentity.
//
// +stateify savable
type mmapObject struct {
	hostdev.MappableBase

	refs    atomic.Int32 `state:"nosave"`
	inodeID uint64
	size    uint64
}

var (
	_ memmap.Mappable        = (*mmapObject)(nil)
	_ memmap.MappingIdentity = (*mmapObject)(nil)
)

func newMmapObject(inodeID, size uint64, backing *hostdev.FDBacking) (*mmapObject, error) {
	aligned, ok := pageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	obj := &mmapObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: backing,
		},
		inodeID: inodeID,
		size:    size,
	}
	obj.refs.Store(1)
	return obj, nil
}

func (o *mmapObject) IncRef() { o.refs.Add(1) }
func (o *mmapObject) DecRef(context.Context) {
	if o.refs.Add(-1) == 0 && o.Backing != nil {
		_ = o.Backing.Close()
	}
}
func (*mmapObject) MappedName(context.Context) string { return "v4l2-buffer" }
func (o *mmapObject) InodeID() uint64                 { return o.inodeID }

// videoDmaBufFD implements a Linux dma-buf guest FD exported by VIDIOC_EXPBUF.
// It implements hostdev.ExternalDmaBuf so virtgpu's DRM_IOCTL_PRIME_FD_TO_HANDLE
// imports hardware-decoded frames for zero-copy KMS overlay scanout or GLES
// compositing.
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

var (
	_ vfs.FileDescriptionImpl = (*videoDmaBufFD)(nil)
	_ hostdev.ExternalDmaBuf  = (*videoDmaBufFD)(nil)
)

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

func (d *videoDmaBufFD) ExternalResHandle() uint32 { return d.frameHandle }
func (d *videoDmaBufFD) ExternalSize() uint64      { return d.size }

func (d *videoDmaBufFD) DupAcquireFenceFD() (int, error) {
	d.mu.Lock()
	srcFence := d.fenceFD
	d.mu.Unlock()
	if srcFence < 0 {
		return -1, nil
	}
	return unix.FcntlInt(uintptr(srcFence), unix.F_DUPFD_CLOEXEC, 0)
}

func (d *videoDmaBufFD) RetainBacking() func() {
	d.file.IncRef()
	return func() {
		d.file.DecRef(context.Background())
	}
}

func (d *videoDmaBufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	return hostdev.StatDmaBuf(ctx, &d.file, d.size, opts)
}

func (*videoDmaBufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

func (d *videoDmaBufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	return hostdev.SeekDmaBuf(d.size, offset, whence)
}

func (d *videoDmaBufFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	obj, err := d.ensureCPUMmapObject()
	if err != nil {
		return err
	}
	if opts.Length == 0 || opts.Offset >= obj.Aligned || opts.Length > obj.Aligned-opts.Offset {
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
		backing, err := hostdev.CreateMemfdBacking("asl-video-readback", d.size)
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

func (*videoDmaBufFD) Epollable() bool { return true }

func (d *videoDmaBufFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case hostdev.DmaBufIoctlSync:
		var buf [8]byte
		if err := copyInStruct(ctx, io, args[2].Pointer(), buf[:]); err != nil {
			return 0, err
		}
		if u64At(buf[:], 0)&^uint64(hostdev.DmaBufSyncValidMask) != 0 {
			return 0, linuxerr.EINVAL
		}
		return 0, nil
	case hostdev.DmaBufSetNameA, hostdev.DmaBufSetNameB:
		return 0, nil
	case hostdev.DmaBufIoctlExportSyncFile:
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
	if flags == 0 || flags&^uint32(hostdev.DmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	dupFence, err := d.DupAcquireFenceFD()
	if err != nil {
		return err
	}
	var fences []*hostdev.HostFence
	if dupFence >= 0 {
		hf, err := hostdev.NewHostFence(dupFence)
		if err != nil {
			return err
		}
		defer hf.DecRef()
		fences = []*hostdev.HostFence{hf}
	}
	desc, err := hostdev.NewSyncFileFD(t, "asl-video", "mediacodec", fences)
	if err != nil {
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
