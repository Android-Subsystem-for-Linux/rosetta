//go:build linux || android

package v4l2

import (
	"errors"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func codecProducerKey(socketPath string) string  { return "codec:" + socketPath }
func cameraProducerKey(socketPath string) string { return "camera:" + socketPath }

// videoDmaBufFD implements a Linux dma-buf guest FD exported by /dev/video32
// VIDIOC_EXPBUF. It supports:
//   - 0-hop local codec frame reuse into /dev/video33 (LocalCodecFrameDmaBuf)
//   - cross-process AHB pool leasing to DisplayTrade/KMS (PooledExternalDmaBuf)
//   - legacy ExternalDmaBuf import & CPU readback mmap fallback
//
// +stateify savable
type videoDmaBufFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	file vfs.FileDescription

	fenceFD     int                `state:"nosave"`
	frameHandle uint32             `state:"nosave"`
	poolID      uint64             `state:"nosave"`
	bufID       uint64             `state:"nosave"`
	generation  uint64             `state:"nosave"`
	width       uint32             `state:"nosave"`
	height      uint32             `state:"nosave"`
	fourcc      uint32             `state:"nosave"`
	size        uint64             `state:"nosave"`
	cpuReady    bool               `state:"nosave"`
	socketPath  string             `state:"nosave"`
	client      *codecClient       `state:"nosave"`
	broker      *hostdev.AhbBroker `state:"nosave"`

	mu          sync.Mutex  `state:"nosave"`
	cpuMmapObj  *mmapObject `state:"nosave"`
	fallbackObj *mmapObject `state:"nosave"`
}

var (
	_ vfs.FileDescriptionImpl       = (*videoDmaBufFD)(nil)
	_ hostdev.ExternalDmaBuf        = (*videoDmaBufFD)(nil)
	_ hostdev.LocalCodecFrameDmaBuf = (*videoDmaBufFD)(nil)
	_ hostdev.PooledExternalDmaBuf  = (*videoDmaBufFD)(nil)
)

type videoDmaBufParams struct {
	openFlags   uint32
	fenceFD     int
	frameHandle uint32
	poolID      uint64
	bufID       uint64
	generation  uint64
	width       uint32
	height      uint32
	fourcc      uint32
	size        uint64
	cpuReady    bool
	socketPath  string
	client      *codecClient
	broker      *hostdev.AhbBroker
	fallbackObj *mmapObject
}

func newVideoDmaBufFD(t *kernel.Task, p videoDmaBufParams) (*vfs.FileDescription, error) {
	if p.fallbackObj != nil {
		p.fallbackObj.IncRef()
	}
	d := &videoDmaBufFD{
		fenceFD:     p.fenceFD,
		frameHandle: p.frameHandle,
		poolID:      p.poolID,
		bufID:       p.bufID,
		generation:  p.generation,
		width:       p.width,
		height:      p.height,
		fourcc:      p.fourcc,
		size:        p.size,
		cpuReady:    p.cpuReady,
		socketPath:  p.socketPath,
		client:      p.client,
		broker:      p.broker,
		fallbackObj: p.fallbackObj,
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("dmabuf")
	defer vd.DecRef(t)
	if err := d.file.Init(d, p.openFlags, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		d.Release(t)
		return nil, err
	}
	return &d.file, nil
}

func (d *videoDmaBufFD) Release(ctx context.Context) {
	d.mu.Lock()
	fenceFD := d.fenceFD
	cpuObj := d.cpuMmapObj
	fbObj := d.fallbackObj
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
}

func (d *videoDmaBufFD) ExternalResHandle() uint32 { return d.frameHandle }
func (d *videoDmaBufFD) ExternalSize() uint64      { return d.size }
func (d *videoDmaBufFD) ProducerKey() string       { return codecProducerKey(d.socketPath) }
func (d *videoDmaBufFD) SlotKey() uint64           { return uint64(d.frameHandle) }

func (d *videoDmaBufFD) LocalCodecFrameHandle() (uint32, bool) {
	return d.frameHandle, d.frameHandle != 0
}

func (d *videoDmaBufFD) DupAcquireFenceFD() (int, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.fenceFD < 0 {
		return -1, nil
	}
	return unix.FcntlInt(uintptr(d.fenceFD), unix.F_DUPFD_CLOEXEC, 0)
}

func (d *videoDmaBufFD) RetainBacking() func() {
	d.file.IncRef()
	return func() {
		d.file.DecRef(context.Background())
	}
}

func (d *videoDmaBufFD) EnsureLeasedToPeer(
	consumerKey string,
	attachConsumer func(ctrlFD, sideFD int) (uint64, error),
) (hostdev.AhbLease, error) {
	if d.frameHandle == 0 || d.client == nil || d.broker == nil {
		return hostdev.AhbLease{}, linuxerr.ENODEV
	}
	return leaseWithAhbRetry(d.broker, d.ProducerKey(), consumerKey, d.client.attachAhbConsumer, attachConsumer, func(peerID uint64) (hostdev.AhbLease, error) {
		poolID, bufID, gen, err := d.client.leaseFrame(d.frameHandle, peerID)
		if err != nil {
			return hostdev.AhbLease{}, err
		}
		return hostdev.AhbLease{
			PoolID:     poolID,
			BufID:      bufID,
			Generation: gen,
			Width:      d.width,
			Height:     d.height,
			FourCC:     d.fourcc,
		}, nil
	})
}

func (d *videoDmaBufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	return hostdev.StatDmaBuf(ctx, &d.file, d.size, opts)
}

func (*videoDmaBufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

func (d *videoDmaBufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	return hostdev.SeekDmaBuf(d.size, offset, whence)
}

func (d *videoDmaBufFD) ConfigureMMap(ctx context.Context, opts *memmap.MMapOpts) error {
	obj, err := d.ensureCPUMmapObject()
	if err != nil {
		return err
	}
	defer obj.DecRef(ctx)
	return configureSlotMMap(opts, obj, opts.Offset)
}

func (d *videoDmaBufFD) ensureCPUMmapObject() (*mmapObject, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.cpuMmapObj != nil {
		d.cpuMmapObj.IncRef()
		return d.cpuMmapObj, nil
	}
	if d.cpuReady && d.fallbackObj != nil {
		d.fallbackObj.IncRef()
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
		obj.IncRef()
		return obj, nil
	}
	if d.fallbackObj != nil {
		d.fallbackObj.IncRef()
		return d.fallbackObj, nil
	}
	return nil, linuxerr.ENODEV
}

func (*videoDmaBufFD) Epollable() bool { return true }

func (d *videoDmaBufFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	return handleDmaBufIoctl(ctx, io, args, "asl-video", "mediacodec", d.DupAcquireFenceFD)
}

// cameraSlotRef is the shared mutable slot state bound to both a V4L2 camera
// capture slot and every cameraDmaBufFD exported from that slot. Exporting
// before STREAMON succeeds and subsequent DQBUFs atomically refresh the active
// (poolID, bufID, generation, acquireFenceFD, width, height, fourcc) tuple.
type cameraSlotRef struct {
	refs       atomic.Int32
	slotIndex  uint32
	socketPath string
	broker     *hostdev.AhbBroker

	mu         sync.Mutex
	client     *cameraClient
	hwMode     bool
	cpuObj     *mmapObject
	size       uint64
	width      uint32
	height     uint32
	fourcc     uint32
	poolID     uint64
	bufID      uint64
	generation uint64
	fenceFD    int
}

func newCameraSlotRef(slotIndex uint32, socketPath string, broker *hostdev.AhbBroker, width, height, fourcc uint32, size uint64) *cameraSlotRef {
	r := &cameraSlotRef{
		slotIndex:  slotIndex,
		socketPath: socketPath,
		broker:     broker,
		width:      width,
		height:     height,
		fourcc:     fourcc,
		size:       size,
		fenceFD:    -1,
	}
	r.refs.Store(1)
	return r
}

func (r *cameraSlotRef) incRef() { r.refs.Add(1) }

func (r *cameraSlotRef) decRef(ctx context.Context) {
	if r.refs.Add(-1) != 0 {
		return
	}
	r.mu.Lock()
	fenceFD := r.fenceFD
	cpuObj := r.cpuObj
	r.fenceFD = -1
	r.cpuObj = nil
	r.client = nil
	r.mu.Unlock()
	if cpuObj != nil {
		cpuObj.DecRef(ctx)
	}
	if fenceFD >= 0 {
		_ = unix.Close(fenceFD)
	}
}

func (r *cameraSlotRef) bindMode(ctx context.Context, client *cameraClient, hwMode bool, cpuObj *mmapObject, width, height, fourcc uint32, size uint64) {
	if cpuObj != nil {
		cpuObj.IncRef()
	}
	r.mu.Lock()
	oldObj := r.cpuObj
	r.client = client
	r.hwMode = hwMode
	r.cpuObj = cpuObj
	r.width = width
	r.height = height
	r.fourcc = fourcc
	r.size = size
	r.mu.Unlock()
	if oldObj != nil {
		oldObj.DecRef(ctx)
	}
}

func (r *cameraSlotRef) detachClient() {
	r.mu.Lock()
	oldFence := r.fenceFD
	r.client = nil
	r.fenceFD = -1
	r.poolID = 0
	r.bufID = 0
	r.generation = 0
	r.mu.Unlock()
	if oldFence >= 0 {
		_ = unix.Close(oldFence)
	}
}

func (r *cameraSlotRef) updateFrame(poolID, bufID, generation uint64, fenceFD int, width, height, fourcc uint32, size uint64) {
	r.mu.Lock()
	oldFence := r.fenceFD
	r.poolID = poolID
	r.bufID = bufID
	r.generation = generation
	r.fenceFD = fenceFD
	if width > 0 && height > 0 {
		r.width = width
		r.height = height
	}
	if fourcc != 0 {
		r.fourcc = fourcc
	}
	if size > 0 {
		r.size = size
	}
	r.mu.Unlock()
	if oldFence >= 0 {
		_ = unix.Close(oldFence)
	}
}

// cameraDmaBufFD implements a mutable slot-bound Linux dma-buf FD exported by
// /dev/video0..N VIDIOC_EXPBUF.
//
// +stateify savable
type cameraDmaBufFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	file vfs.FileDescription

	slot *cameraSlotRef `state:"nosave"`
}

var (
	_ vfs.FileDescriptionImpl      = (*cameraDmaBufFD)(nil)
	_ hostdev.ExternalDmaBuf       = (*cameraDmaBufFD)(nil)
	_ hostdev.PooledExternalDmaBuf = (*cameraDmaBufFD)(nil)
	_ hostdev.CPUBackingDmaBuf     = (*cameraDmaBufFD)(nil)
)

func newCameraDmaBufFD(t *kernel.Task, openFlags uint32, slot *cameraSlotRef) (*vfs.FileDescription, error) {
	slot.incRef()
	d := &cameraDmaBufFD{slot: slot}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("dmabuf")
	defer vd.DecRef(t)
	if err := d.file.Init(d, openFlags, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		slot.decRef(t)
		return nil, err
	}
	return &d.file, nil
}

func (d *cameraDmaBufFD) Release(ctx context.Context) {
	if d.slot != nil {
		d.slot.decRef(ctx)
		d.slot = nil
	}
}

func (d *cameraDmaBufFD) ExternalResHandle() uint32 {
	d.slot.mu.Lock()
	defer d.slot.mu.Unlock()
	if !d.slot.hwMode || d.slot.bufID == 0 {
		return 0
	}
	return uint32(d.slot.bufID)
}

func (d *cameraDmaBufFD) ExternalSize() uint64 {
	d.slot.mu.Lock()
	defer d.slot.mu.Unlock()
	return d.slot.size
}

func (d *cameraDmaBufFD) ProducerKey() string { return cameraProducerKey(d.slot.socketPath) }
func (d *cameraDmaBufFD) SlotKey() uint64     { return uint64(d.slot.slotIndex) }

func (d *cameraDmaBufFD) DupAcquireFenceFD() (int, error) {
	d.slot.mu.Lock()
	defer d.slot.mu.Unlock()
	if d.slot.fenceFD < 0 {
		return -1, nil
	}
	return unix.FcntlInt(uintptr(d.slot.fenceFD), unix.F_DUPFD_CLOEXEC, 0)
}

func (d *cameraDmaBufFD) RetainBacking() func() {
	d.file.IncRef()
	return func() {
		d.file.DecRef(context.Background())
	}
}

func (d *cameraDmaBufFD) CPUMemfdBacking() (int, uint64, func(), bool) {
	d.slot.mu.Lock()
	if d.slot.hwMode || d.slot.cpuObj == nil || d.slot.cpuObj.Backing == nil {
		d.slot.mu.Unlock()
		return -1, 0, nil, false
	}
	obj := d.slot.cpuObj
	fd := obj.Backing.FD()
	if fd < 0 {
		d.slot.mu.Unlock()
		return -1, 0, nil, false
	}
	obj.IncRef()
	size := d.slot.size
	d.slot.mu.Unlock()
	return fd, size, func() { obj.DecRef(context.Background()) }, true
}

func (d *cameraDmaBufFD) EnsureLeasedToPeer(
	consumerKey string,
	attachConsumer func(ctrlFD, sideFD int) (uint64, error),
) (hostdev.AhbLease, error) {
	d.slot.mu.Lock()
	hwMode := d.slot.hwMode
	client := d.slot.client
	fourcc := d.slot.fourcc
	d.slot.mu.Unlock()
	if !hwMode || client == nil || d.slot.broker == nil {
		return hostdev.AhbLease{}, linuxerr.ENODEV
	}
	return leaseWithAhbRetry(d.slot.broker, d.ProducerKey(), consumerKey, client.attachAhbConsumer, attachConsumer, func(peerID uint64) (hostdev.AhbLease, error) {
		resp, err := client.leaseSlot(d.slot.slotIndex, peerID)
		if err != nil {
			return hostdev.AhbLease{}, err
		}
		return hostdev.AhbLease{
			PoolID:     resp.poolID,
			BufID:      resp.bufID,
			Generation: resp.generation,
			Width:      resp.width,
			Height:     resp.height,
			FourCC:     fourcc,
		}, nil
	})
}

func (d *cameraDmaBufFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	return hostdev.StatDmaBuf(ctx, &d.file, d.ExternalSize(), opts)
}

func (*cameraDmaBufFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

func (d *cameraDmaBufFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	return hostdev.SeekDmaBuf(d.ExternalSize(), offset, whence)
}

func (d *cameraDmaBufFD) ConfigureMMap(ctx context.Context, opts *memmap.MMapOpts) error {
	d.slot.mu.Lock()
	hwMode := d.slot.hwMode
	obj := d.slot.cpuObj
	if !hwMode && obj != nil {
		obj.IncRef()
	}
	d.slot.mu.Unlock()
	if hwMode || obj == nil {
		return linuxerr.EINVAL
	}
	defer obj.DecRef(ctx)
	return configureSlotMMap(opts, obj, opts.Offset)
}

func (*cameraDmaBufFD) Epollable() bool { return true }

func (d *cameraDmaBufFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	return handleDmaBufIoctl(ctx, io, args, "asl-camera", "camera2", d.DupAcquireFenceFD)
}

func handleDmaBufIoctl(
	ctx context.Context,
	io usermem.IO,
	args arch.SyscallArguments,
	name, driver string,
	dupFenceFn func() (int, error),
) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case hostdev.DmaBufIoctlSync:
		var buf [8]byte
		if err := hostdev.CopyInStruct(ctx, io, args[2].Pointer(), buf[:], len(buf)); err != nil {
			return 0, err
		}
		if hostdev.U64At(buf[:], 0)&^uint64(hostdev.DmaBufSyncValidMask) != 0 {
			return 0, linuxerr.EINVAL
		}
		return 0, nil
	case hostdev.DmaBufSetNameA, hostdev.DmaBufSetNameB:
		return 0, nil
	case hostdev.DmaBufIoctlExportSyncFile:
		return 0, hostdev.InstallExportedSyncFile(t, io, args[2].Pointer(), name, driver, func(uint32) ([]*hostdev.HostFence, error) {
			dupFence, err := dupFenceFn()
			if err != nil || dupFence < 0 {
				return nil, err
			}
			hf, err := hostdev.NewHostFence(dupFence)
			if err != nil {
				return nil, err
			}
			return []*hostdev.HostFence{hf}, nil
		})
	default:
		return 0, linuxerr.ENOTTY
	}
}

func leaseWithAhbRetry(
	broker *hostdev.AhbBroker,
	prodKey, consumerKey string,
	attachProducer, attachConsumer func(ctrlFD, sideFD int) (uint64, error),
	leaseFn func(peerID uint64) (hostdev.AhbLease, error),
) (hostdev.AhbLease, error) {
	for attempt := range 2 {
		ch, err := broker.EnsureChannel(prodKey, consumerKey, attachProducer, attachConsumer)
		if err != nil {
			return hostdev.AhbLease{}, err
		}
		lease, err := leaseFn(ch.ProducerPeerID)
		if err == nil {
			lease.PeerChannelID = ch.ConsumerChannelID
			return lease, nil
		}
		if attempt == 0 && isStalePeerError(err) {
			broker.InvalidatePair(prodKey, consumerKey)
			continue
		}
		return hostdev.AhbLease{}, err
	}
	return hostdev.AhbLease{}, linuxerr.EIO
}

func isStalePeerError(err error) bool {
	return errors.Is(err, unix.ENOENT) || errors.Is(err, unix.EPIPE) || errors.Is(err, unix.ECONNRESET) || errors.Is(err, linuxerr.EPIPE)
}
