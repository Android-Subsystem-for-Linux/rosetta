//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func ioctlVersion(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmVersion]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	// DrmVirtGpuDevice::openDevice requires name=="virtio_gpu" and version_major==0.
	hostdev.Put32(buf[:], 0, 0)
	hostdev.Put32(buf[:], 4, 1)
	hostdev.Put32(buf[:], 8, 0)
	if err := copyDRMString(ctx, io, buf[:], 16, 24, driverName); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 32, 40, driverDate); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 48, 56, driverDesc); err != nil {
		return err
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func copyDRMString(ctx context.Context, io usermem.IO, buf []byte, lenOff, ptrOff int, val string) error {
	userLen := hostdev.U64At(buf, lenOff)
	userPtr := hostdev.U64At(buf, ptrOff)
	if userPtr != 0 && userLen > 0 {
		n := int(min(userLen, uint64(len(val))))
		if _, err := io.CopyOut(ctx, hostarch.Addr(userPtr), []byte(val[:n]), usermem.IOOpts{}); err != nil {
			return err
		}
	}
	hostdev.Put64(buf, lenOff, uint64(len(val)))
	return nil
}

func ioctlGetCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGetCap]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	var val uint64
	switch hostdev.U64At(buf[:], 0) {
	case drmCapDumbBuffer, drmCapVBlankHighCrtc, drmCapTimestampMonotonic,
		drmCapAddFB2Modifiers, drmCapCrtcInVBlankEvent, drmCapSyncobj, drmCapSyncobjTimeline:
		val = 1
	case drmCapDumbPreferredDepth:
		val = 24
	case drmCapDumbPreferShadow, drmCapAsyncPageFlip, drmCapPageFlipTarget, drmCapAtomicAsyncPageFlip:
		val = 0
	case drmCapPrime:
		val = drmPrimeCapImport | drmPrimeCapExport
	case drmCapCursorWidth, drmCapCursorHeight:
		val = kmsCursorDim
	default:
		return linuxerr.EINVAL
	}
	hostdev.Put64(buf[:], 8, val)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlGemClose(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGemClose]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	var releaseObj *gemObject
	if ok {
		entry.refCount--
		if entry.refCount == 0 {
			delete(c.handles, boHandle)
			if c.conn != nil && entry.attached {
				_ = c.conn.ctxDetachResource(entry.attachedCtx, entry.obj.resHandle)
			}
			releaseObj = entry.obj
		}
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.EINVAL
	}
	if releaseObj != nil {
		releaseObj.decRef()
	}
	return nil
}

func (c *drmFD) ioctlPrimeHandleToFD(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmPrimeHandle]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 0)
	flags := hostdev.U32At(buf[:], 4)
	if flags&^uint32(drmCloexec|drmRDWR) != 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	if ok {
		entry.obj.incRef()
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	defer entry.obj.decRef()

	openFlags := uint32(0) // O_RDONLY
	if flags&drmRDWR != 0 {
		openFlags = 0x2 // O_RDWR
	}
	desc, err := newDmabufFD(t, c.dev, entry.obj, openFlags)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return hostdev.InstallFDAndCopyOut(t, io, addr, buf[:], usize, 8, desc, kernel.FDFlags{CloseOnExec: flags&drmCloexec != 0})
}

func (c *drmFD) ioctlPrimeFDToHandle(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmPrimeHandle]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	fdNum := int32(hostdev.U32At(buf[:], 8))
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EBADF
	}
	defer file.DecRef(t)

	switch impl := file.Impl().(type) {
	case *dmabufFD:
		if impl.obj == nil {
			return linuxerr.EINVAL
		}
		return c.importGemObject(t, io, addr, usize, buf[:], impl.obj)
	case hostdev.PooledExternalDmaBuf:
		return c.importPooledExternalDmaBuf(t, io, addr, usize, buf[:], impl)
	case hostdev.ExternalDmaBuf:
		return c.importExternalDmaBuf(t, io, addr, usize, buf[:], impl)
	default:
		return linuxerr.EINVAL
	}
}

func (c *drmFD) importGemObject(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, buf []byte, obj *gemObject) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	for handle, existing := range c.handles {
		if existing.obj == obj {
			existing.refCount++
			hostdev.Put32(buf, 0, handle)
			if err := hostdev.CopyOutStruct(t, io, addr, buf, usize); err != nil {
				existing.refCount--
				return err
			}
			return nil
		}
	}
	attached := false
	var ctxID uint32
	var conn *kumquatConn
	if obj.kind == gemKindVirtgpu {
		var err error
		conn, err = c.ensureConnLocked()
		if err != nil {
			return err
		}
		ctxID, err = c.ensureContextLocked()
		if err != nil {
			return err
		}
		if err := conn.ctxAttachResource(ctxID, obj.resHandle); err != nil {
			return err
		}
		attached = true
	}
	obj.incRef()
	handle := c.allocHandleLocked(obj, attached, ctxID)
	hostdev.Put32(buf, 0, handle)
	if err := hostdev.CopyOutStruct(t, io, addr, buf, usize); err != nil {
		delete(c.handles, handle)
		if attached && conn != nil {
			_ = conn.ctxDetachResource(ctxID, obj.resHandle)
		}
		obj.decRef()
		return err
	}
	return nil
}

func (c *drmFD) importExternalDmaBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, buf []byte, ext hostdev.ExternalDmaBuf) error {
	resHandle := ext.ExternalResHandle()
	if resHandle == 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	for handle, existing := range c.handles {
		if existing.obj.kind == gemKindExternal && existing.obj.resHandle == resHandle {
			existing.refCount++
			hostdev.Put32(buf, 0, handle)
			if err := hostdev.CopyOutStruct(t, io, addr, buf, usize); err != nil {
				existing.refCount--
				return err
			}
			return nil
		}
	}
	obj, err := newExternalGemObject(ext)
	if err != nil {
		return err
	}
	handle := c.allocHandleLocked(obj, false, 0)
	hostdev.Put32(buf, 0, handle)
	if err := hostdev.CopyOutStruct(t, io, addr, buf, usize); err != nil {
		delete(c.handles, handle)
		obj.decRef()
		return err
	}
	return nil
}

func (c *drmFD) importPooledExternalDmaBuf(
	t *kernel.Task,
	io usermem.IO,
	addr hostarch.Addr,
	usize int,
	buf []byte,
	pbuf hostdev.PooledExternalDmaBuf,
) error {
	if c.dev == nil || c.dev.kms == nil {
		return linuxerr.ENODEV
	}
	host := c.dev.kms.hostClient()
	if host == nil {
		return linuxerr.ENODEV
	}
	lease, err := pbuf.EnsureLeasedToPeer(c.dev.displayPeerKey(), host.attachAhbProducer)
	if err != nil {
		return err
	}
	acquireFD, err := pbuf.DupAcquireFenceFD()
	if err != nil {
		return err
	}
	defer func() {
		if acquireFD >= 0 {
			_ = unix.Close(acquireFD)
		}
	}()

	key := extImportKey{
		producerKey: pbuf.ProducerKey(),
		slotKey:     pbuf.SlotKey(),
	}
	c.dev.extMu.Lock()
	existing := c.dev.extImports[key]
	if existing != nil && !existing.tryIncRef() {
		existing = nil
	}
	c.dev.extMu.Unlock()

	if existing != nil {
		defer existing.decRef()
		if _, err := host.importExternalAhb(
			lease.PeerChannelID, lease.PoolID, lease.BufID, lease.Generation,
			lease.Width, lease.Height, lease.FourCC, existing.resHandle, acquireFD,
		); err != nil {
			return err
		}
		if err := attachExternalAcquireFence(existing, &acquireFD); err != nil {
			return err
		}
		return c.importGemObject(t, io, addr, usize, buf, existing)
	}

	size := pbuf.ExternalSize()
	aligned, ok := hostdev.PageRoundUp(size)
	if !ok {
		return linuxerr.EINVAL
	}
	resHandle, err := host.importExternalAhb(
		lease.PeerChannelID, lease.PoolID, lease.BufID, lease.Generation,
		lease.Width, lease.Height, lease.FourCC, 0, acquireFD,
	)
	if err != nil {
		return err
	}
	obj := c.dev.newPooledExternalGemObject(key, resHandle, size, aligned, pbuf.RetainBacking())
	defer obj.decRef()
	if err := attachExternalAcquireFence(obj, &acquireFD); err != nil {
		return err
	}
	return c.importGemObject(t, io, addr, usize, buf, obj)
}

func attachExternalAcquireFence(obj *gemObject, acquireFD *int) error {
	if *acquireFD < 0 {
		return nil
	}
	fd := *acquireFD
	*acquireFD = -1
	hf, err := hostdev.NewHostFence(fd)
	if err != nil {
		return err
	}
	obj.importSyncFile([]*hostdev.HostFence{hf}, true)
	hf.DecRef()
	return nil
}
