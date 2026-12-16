//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func ioctlVersion(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmVersion]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	// DrmVirtGpuDevice::openDevice requires name=="virtio_gpu" and version_major==0.
	put32(buf[:], 0, 0)
	put32(buf[:], 4, 1)
	put32(buf[:], 8, 0)
	if err := copyDRMString(ctx, io, buf[:], 16, 24, driverName); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 32, 40, driverDate); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 48, 56, driverDesc); err != nil {
		return err
	}
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func copyDRMString(ctx context.Context, io usermem.IO, buf []byte, lenOff, ptrOff int, val string) error {
	userLen := u64At(buf, lenOff)
	userPtr := u64At(buf, ptrOff)
	if userPtr != 0 && userLen > 0 {
		n := int(min(userLen, uint64(len(val))))
		if _, err := io.CopyOut(ctx, hostarch.Addr(userPtr), []byte(val[:n]), usermem.IOOpts{}); err != nil {
			return err
		}
	}
	put64(buf, lenOff, uint64(len(val)))
	return nil
}

func ioctlGetCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGetCap]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	var val uint64
	switch u64At(buf[:], 0) {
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
	put64(buf[:], 8, val)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlGemClose(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGemClose]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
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
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	flags := u32At(buf[:], 4)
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
	desc, err := newDmabufFD(t, entry.obj, openFlags)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: flags&drmCloexec != 0})
	if err != nil {
		return err
	}
	put32(buf[:], 8, uint32(num))
	if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

func (c *drmFD) ioctlPrimeFDToHandle(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmPrimeHandle]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	fdNum := int32(u32At(buf[:], 8))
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
			put32(buf, 0, handle)
			if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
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
	put32(buf, 0, handle)
	if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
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
			put32(buf, 0, handle)
			if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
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
	put32(buf, 0, handle)
	if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
		delete(c.handles, handle)
		obj.decRef()
		return err
	}
	return nil
}
