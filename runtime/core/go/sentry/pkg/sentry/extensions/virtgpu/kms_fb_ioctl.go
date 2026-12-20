//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (c *drmFD) ioctlModeAddFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	width := hostdev.U32At(buf[:], 4)
	height := hostdev.U32At(buf[:], 8)
	pitch := hostdev.U32At(buf[:], 12)
	bpp := hostdev.U32At(buf[:], 16)
	depth := hostdev.U32At(buf[:], 20)
	handle := hostdev.U32At(buf[:], 24)

	var fmtFourcc uint32
	switch {
	case depth == 24 && bpp == 32:
		fmtFourcc = drmFormatXRGB8888
	case depth == 32 && bpp == 32:
		fmtFourcc = drmFormatARGB8888
	case depth == 16 && bpp == 16:
		fmtFourcc = drmFormatRGB565
	default:
		return linuxerr.EINVAL
	}
	fbID, err := c.createFB(width, height, fmtFourcc, 0, [4]uint32{handle}, [4]uint32{pitch}, [4]uint32{0}, drmFormatModLinear)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 0, fbID)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		_ = c.removeFB(fbID, false)
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeAddFB2(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd2]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	width := hostdev.U32At(buf[:], 4)
	height := hostdev.U32At(buf[:], 8)
	fmtFourcc := hostdev.U32At(buf[:], 12)
	flags := hostdev.U32At(buf[:], 16)
	if flags&^uint32(drmModeFBInterlaced|drmModeFBModifiers) != 0 {
		return linuxerr.EINVAL
	}
	var handles, pitches, offsets [4]uint32
	var mods [4]uint64
	for i := range 4 {
		handles[i] = hostdev.U32At(buf[:], 20+i*4)
		pitches[i] = hostdev.U32At(buf[:], 36+i*4)
		offsets[i] = hostdev.U32At(buf[:], 52+i*4)
		mods[i] = hostdev.U64At(buf[:], 72+i*8)
	}
	mod := drmFormatModLinear
	if flags&drmModeFBModifiers != 0 {
		if mods[0] != drmFormatModLinear && mods[0] != drmFormatModInvalid {
			return linuxerr.EINVAL
		}
		mod = mods[0]
	}
	fbID, err := c.createFB(width, height, fmtFourcc, flags, handles, pitches, offsets, mod)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 0, fbID)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		_ = c.removeFB(fbID, false)
		return err
	}
	return nil
}

func (c *drmFD) createFB(
	width, height, fmtFourcc, flags uint32,
	handles, pitches, offsets [4]uint32,
	modifier uint64,
) (uint32, error) {
	if width == 0 || height == 0 || width > kmsMaxDim || height > kmsMaxDim || handles[0] == 0 {
		return 0, linuxerr.EINVAL
	}
	c.mu.Lock()
	entry, ok := c.handles[handles[0]]
	if ok {
		entry.obj.incRef()
	}
	c.mu.Unlock()
	if !ok {
		return 0, linuxerr.ENOENT
	}
	obj := entry.obj

	numPlanes := 1
	for i := 1; i < 4; i++ {
		if handles[i] != 0 {
			numPlanes = i + 1
		}
	}

	kms := c.dev.kms
	kms.mu.Lock()
	fbID := kms.allocObjIDLocked()
	host := kms.client
	kms.mu.Unlock()

	if host != nil {
		var bufKind uint32
		memFD := -1
		switch obj.kind {
		case gemKindDumb:
			bufKind = kmsBufKindDumb
			if obj.Backing != nil {
				memFD = obj.Backing.FD()
			}
			if memFD < 0 {
				obj.decRef()
				return 0, linuxerr.EBADF
			}
		case gemKindExternal:
			bufKind = kmsBufKindExternalAhb
		default:
			bufKind = kmsBufKindVirtgpuRes
		}
		if err := host.addFB(fbID, bufKind, obj.resHandle, width, height, fmtFourcc, pitches[0], offsets[0], modifier, memFD); err != nil {
			obj.decRef()
			return 0, err
		}
	}

	fb := &kmsFB{
		id:        fbID,
		owner:     c,
		obj:       obj,
		width:     width,
		height:    height,
		fourcc:    fmtFourcc,
		flags:     flags,
		pitches:   pitches,
		offsets:   offsets,
		modifier:  modifier,
		numPlanes: numPlanes,
	}
	kms.mu.Lock()
	kms.fbs[fbID] = fb
	kms.mu.Unlock()
	return fbID, nil
}

func (c *drmFD) ioctlModeRmFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.removeFB(hostdev.U32At(buf[:], 0), false)
}

func (c *drmFD) ioctlModeCloseFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCloseFB]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 4) != 0 {
		return linuxerr.EINVAL
	}
	return c.removeFB(hostdev.U32At(buf[:], 0), true)
}

func (c *drmFD) removeFB(fbID uint32, deferIfInUse bool) error {
	kms := c.dev.kms
	kms.mu.Lock()
	fb, ok := kms.fbs[fbID]
	if !ok || fb.owner != c {
		kms.mu.Unlock()
		return linuxerr.ENOENT
	}
	if deferIfInUse && kms.fbInUseLocked(fbID) {
		fb.closed = true
		kms.mu.Unlock()
		return nil
	}
	delete(kms.fbs, fbID)
	for i := range kmsNumPlanes {
		if kms.planes[i].fbID == fbID {
			kms.planes[i].fbID = 0
			kms.planes[i].crtcID = 0
		}
	}
	host := kms.client
	kms.mu.Unlock()

	if host != nil {
		_ = host.rmFB(fbID)
	}
	if fb.obj != nil {
		fb.obj.decRef()
	}
	return nil
}

func (c *drmFD) acquireFBHandle(fbID uint32, multiPlane bool) (*kmsFB, uint32, uint32, error) {
	kms := c.dev.kms
	isMaster := kms.isMaster(c)
	kms.mu.Lock()
	fb, ok := kms.fbs[fbID]
	if ok && fb.obj != nil && isMaster {
		fb.obj.incRef()
	}
	kms.mu.Unlock()
	if !ok {
		return nil, 0, 0, linuxerr.ENOENT
	}
	refDelta := uint32(1)
	if multiPlane {
		refDelta = uint32(max(fb.numPlanes, 1))
	}
	var handle uint32
	if isMaster && fb.obj != nil {
		c.mu.Lock()
		var reused bool
		handle, reused = c.addHandleRefLocked(fb.obj, refDelta)
		c.mu.Unlock()
		if reused {
			fb.obj.decRef()
		}
	}
	return fb, handle, refDelta, nil
}

func (c *drmFD) ioctlModeGetFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fb, handle, refDelta, err := c.acquireFBHandle(hostdev.U32At(buf[:], 0), false)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 4, fb.width)
	hostdev.Put32(buf[:], 8, fb.height)
	hostdev.Put32(buf[:], 12, fb.pitches[0])
	hostdev.Put32(buf[:], 16, 32)
	hostdev.Put32(buf[:], 20, 24)
	hostdev.Put32(buf[:], 24, handle)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		if handle != 0 {
			c.rollbackHandle(handle, fb.obj, refDelta)
		}
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeGetFB2(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd2]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fb, handle, refDelta, err := c.acquireFBHandle(hostdev.U32At(buf[:], 0), true)
	if err != nil {
		return err
	}
	hostdev.Put32(buf[:], 4, fb.width)
	hostdev.Put32(buf[:], 8, fb.height)
	hostdev.Put32(buf[:], 12, fb.fourcc)
	hostdev.Put32(buf[:], 16, fb.flags|drmModeFBModifiers)
	for i := range 4 {
		if i < fb.numPlanes {
			hostdev.Put32(buf[:], 20+i*4, handle)
			hostdev.Put32(buf[:], 36+i*4, fb.pitches[i])
			hostdev.Put32(buf[:], 52+i*4, fb.offsets[i])
			hostdev.Put64(buf[:], 72+i*8, fb.modifier)
		} else {
			hostdev.Put32(buf[:], 20+i*4, 0)
			hostdev.Put32(buf[:], 36+i*4, 0)
			hostdev.Put32(buf[:], 52+i*4, 0)
			hostdev.Put64(buf[:], 72+i*8, 0)
		}
	}
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		if handle != 0 {
			c.rollbackHandle(handle, fb.obj, refDelta)
		}
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeCreateDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCreateDumb]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	height := hostdev.U32At(buf[:], 0)
	width := hostdev.U32At(buf[:], 4)
	bpp := hostdev.U32At(buf[:], 8)
	if width == 0 || height == 0 || width > kmsMaxDim || height > kmsMaxDim {
		return linuxerr.EINVAL
	}
	if bpp != 8 && bpp != 16 && bpp != 24 && bpp != 32 {
		return linuxerr.EINVAL
	}
	pitch := ((width * (bpp / 8)) + 63) &^ 63
	size := uint64(pitch) * uint64(height)
	obj, err := newDumbGemObject(size)
	if err != nil {
		return err
	}
	c.mu.Lock()
	handle := c.allocHandleLocked(obj, false, 0)
	c.mu.Unlock()

	hostdev.Put32(buf[:], 16, handle)
	hostdev.Put32(buf[:], 20, pitch)
	hostdev.Put64(buf[:], 24, obj.size)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		c.rollbackHandle(handle, obj, 1)
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeMapDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeMapDumb]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	handle := hostdev.U32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[handle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	hostdev.Put64(buf[:], 8, entry.mmapOffset)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeDestroyDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeDestroyDumb]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	handle := hostdev.U32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[handle]
	if !ok {
		c.mu.Unlock()
		return linuxerr.ENOENT
	}
	if entry.obj.kind != gemKindDumb {
		c.mu.Unlock()
		return linuxerr.EINVAL
	}
	var releaseObj *gemObject
	entry.refCount--
	if entry.refCount == 0 {
		delete(c.handles, handle)
		releaseObj = entry.obj
	}
	c.mu.Unlock()
	if releaseObj != nil {
		releaseObj.decRef()
	}
	return nil
}

func (c *drmFD) ioctlModeDirtyFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBDirtyCmd]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fbID := hostdev.U32At(buf[:], 0)
	numClips := hostdev.U32At(buf[:], 12)
	clipsPtr := hostarch.Addr(hostdev.U64At(buf[:], 16))
	if numClips > kmsMaxDamage {
		return linuxerr.EINVAL
	}
	var rects []kmsWireRect
	if numClips > 0 && clipsPtr != 0 {
		raw := make([]byte, int(numClips)*sizeDrmClipRect)
		if _, err := io.CopyIn(ctx, clipsPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
		rects = make([]kmsWireRect, numClips)
		for i := range int(numClips) {
			off := i * sizeDrmClipRect
			rects[i] = kmsWireRect{
				x1: int32(hostdev.U16At(raw, off+0)),
				y1: int32(hostdev.U16At(raw, off+2)),
				x2: int32(hostdev.U16At(raw, off+4)),
				y2: int32(hostdev.U16At(raw, off+6)),
			}
		}
	}
	kms := c.dev.kms
	kms.mu.Lock()
	_, ok := kms.fbs[fbID]
	host := kms.client
	kms.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	if host != nil {
		return host.dirtyFB(fbID, rects)
	}
	return nil
}
