//go:build linux || android

package virtgpu

import (
	"slices"
	"time"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (*drmFD) ioctlGetUnique(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmUnique]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	const uniqueName = "platform:virtio_gpu"
	if err := copyDRMString(ctx, io, buf[:], 0, 8, uniqueName); err != nil {
		return err
	}
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlGetMagic(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmAuth]byte
	put32(buf[:], 0, c.dev.kms.getMagic(c))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlAuthMagic(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmAuth]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.dev.kms.authMagic(c, u32At(buf[:], 0))
}

func (c *drmFD) ioctlSetClientCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSetClientCap]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	capID := u64At(buf[:], 0)
	val := u64At(buf[:], 8)
	if val > 1 {
		return linuxerr.EINVAL
	}
	on := val == 1
	c.mu.Lock()
	defer c.mu.Unlock()
	switch capID {
	case drmClientCapStereo3D:
		return nil
	case drmClientCapUniversalPlanes:
		c.universalPlanes = on
		return nil
	case drmClientCapAtomic:
		c.atomic = on
		if on {
			c.universalPlanes = true
			c.aspectRatio = true
		}
		return nil
	case drmClientCapAspectRatio:
		c.aspectRatio = on
		return nil
	case drmClientCapWritebackConnectors:
		return linuxerr.EOPNOTSUPP
	case drmClientCapCursorPlaneHotspot:
		if !c.atomic {
			return linuxerr.EINVAL
		}
		c.cursorHotspot = on
		return nil
	default:
		return linuxerr.EINVAL
	}
}

func (c *drmFD) ioctlModeGetResources(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCardRes]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	kms := c.dev.kms
	kms.mu.Lock()
	var fbIDs []uint32
	for id, fb := range kms.fbs {
		if fb.owner == c && !fb.closed {
			fbIDs = append(fbIDs, id)
		}
	}
	kms.mu.Unlock()
	slices.Sort(fbIDs)

	crtcs := []uint32{kmsCrtcID}
	conns := []uint32{kmsConnectorID}
	encs := []uint32{kmsEncoderID}

	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 0)), u32At(buf[:], 32), fbIDs); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 8)), u32At(buf[:], 36), crtcs); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 16)), u32At(buf[:], 40), conns); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 24)), u32At(buf[:], 44), encs); err != nil {
		return err
	}
	put32(buf[:], 32, uint32(len(fbIDs)))
	put32(buf[:], 36, uint32(len(crtcs)))
	put32(buf[:], 40, uint32(len(conns)))
	put32(buf[:], 44, uint32(len(encs)))
	put32(buf[:], 48, 1)
	put32(buf[:], 52, kmsMaxDim)
	put32(buf[:], 56, 1)
	put32(buf[:], 60, kmsMaxDim)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetCrtc(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCrtc]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 12) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	fbID := kms.planes[kmsPlanePrimary].fbID
	srcX := kms.planes[kmsPlanePrimary].srcX >> 16
	srcY := kms.planes[kmsPlanePrimary].srcY >> 16
	modeValid := uint32(0)
	var mode [sizeDrmModeInfo]byte
	if kms.crtcHasMode {
		modeValid = 1
		mode = kms.crtcMode
	}
	kms.mu.Unlock()

	put32(buf[:], 16, fbID)
	put32(buf[:], 20, srcX)
	put32(buf[:], 24, srcY)
	put32(buf[:], 28, 0) // gamma_size
	put32(buf[:], 32, modeValid)
	copy(buf[36:36+sizeDrmModeInfo], mode[:])
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetEncoder(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetEncoder]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 0) != kmsEncoderID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	crtcID := kms.connCrtcID
	kms.mu.Unlock()

	put32(buf[:], 4, drmModeEncoderDSI)
	put32(buf[:], 8, crtcID)
	put32(buf[:], 12, 1) // possible_crtcs bit 0
	put32(buf[:], 16, 1) // possible_clones
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetConnector(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetConnector]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 48) != kmsConnectorID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	// Forced probe (count_modes == 0): refresh latest host display info.
	if u32At(buf[:], 32) == 0 {
		if host := kms.hostClient(); host != nil {
			if info, err := host.getDisplayInfo(); err == nil {
				kms.mu.Lock()
				kms.applyDisplayLocked(info)
				kms.mu.Unlock()
			}
		}
	}

	c.mu.Lock()
	atomicCap := c.atomic
	c.mu.Unlock()

	kms.mu.Lock()
	modes := append([][sizeDrmModeInfo]byte(nil), kms.modes...)
	mmW, mmH := kms.display.mmWidth, kms.display.mmHeight
	encID := uint32(0)
	if kms.connCrtcID != 0 {
		encID = kmsEncoderID
	}
	propIDs, propVals := kms.connectorPropsLocked(atomicCap)
	kms.mu.Unlock()

	encs := []uint32{kmsEncoderID}
	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 0)), u32At(buf[:], 40), encs); err != nil {
		return err
	}
	if modesPtr := hostarch.Addr(u64At(buf[:], 8)); modesPtr != 0 && int(u32At(buf[:], 32)) >= len(modes) && len(modes) > 0 {
		raw := make([]byte, len(modes)*sizeDrmModeInfo)
		for i := range modes {
			copy(raw[i*sizeDrmModeInfo:], modes[i][:])
		}
		if _, err := io.CopyOut(ctx, modesPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if err := copyOutPropPairs(ctx, io, hostarch.Addr(u64At(buf[:], 16)), hostarch.Addr(u64At(buf[:], 24)), u32At(buf[:], 36), propIDs, propVals); err != nil {
		return err
	}

	put32(buf[:], 32, uint32(len(modes)))
	put32(buf[:], 36, uint32(len(propIDs)))
	put32(buf[:], 40, uint32(len(encs)))
	put32(buf[:], 44, encID)
	put32(buf[:], 52, drmModeConnectorDSI)
	put32(buf[:], 56, 1) // connector_type_id -> DSI-1
	put32(buf[:], 60, drmConnectorConnected)
	put32(buf[:], 64, mmW)
	put32(buf[:], 68, mmH)
	put32(buf[:], 72, drmSubpixelUnknown)
	put32(buf[:], 76, 0)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPlaneResources(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetPlaneRes]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	c.mu.Lock()
	universal := c.universalPlanes || c.atomic
	c.mu.Unlock()

	var ids []uint32
	kms := c.dev.kms
	kms.mu.Lock()
	for i := range kmsNumPlanes {
		if universal || kms.planes[i].planeType == drmPlaneTypeOverlay {
			ids = append(ids, kms.planes[i].id)
		}
	}
	kms.mu.Unlock()

	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 0)), u32At(buf[:], 8), ids); err != nil {
		return err
	}
	put32(buf[:], 8, uint32(len(ids)))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPlane(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetPlane]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	planeID := u32At(buf[:], 0)
	idx, ok := planeIndexByID(planeID)
	if !ok {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	p := kms.planes[idx]
	fmts := append([]uint32(nil), p.formats...)
	kms.mu.Unlock()

	if err := copyOutU32List(ctx, io, hostarch.Addr(u64At(buf[:], 24)), u32At(buf[:], 20), fmts); err != nil {
		return err
	}
	put32(buf[:], 4, p.crtcID)
	put32(buf[:], 8, p.fbID)
	put32(buf[:], 12, 1) // possible_crtcs bit 0
	put32(buf[:], 16, 0) // gamma_size
	put32(buf[:], 20, uint32(len(fmts)))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (*drmFD) ioctlModeGetProperty(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetProperty]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	def, ok := kmsPropertyDefs[u32At(buf[:], 16)]
	if !ok {
		return linuxerr.ENOENT
	}
	valsPtr := hostarch.Addr(u64At(buf[:], 0))
	enumsPtr := hostarch.Addr(u64At(buf[:], 8))
	userVals := u32At(buf[:], 56)
	userEnums := u32At(buf[:], 60)

	if len(def.values) > 0 && valsPtr != 0 && int(userVals) >= len(def.values) {
		raw := make([]byte, len(def.values)*8)
		for i, v := range def.values {
			put64(raw, i*8, v)
		}
		if _, err := io.CopyOut(ctx, valsPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if len(def.enums) > 0 && enumsPtr != 0 && int(userEnums) >= len(def.enums) {
		raw := make([]byte, len(def.enums)*sizeDrmModePropEnum)
		for i, e := range def.enums {
			off := i * sizeDrmModePropEnum
			put64(raw, off, e.val)
			copy(raw[off+8:off+39], e.name)
		}
		if _, err := io.CopyOut(ctx, enumsPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}

	put32(buf[:], 20, def.flags)
	clear(buf[24:56])
	copy(buf[24:55], def.name)
	put32(buf[:], 56, uint32(len(def.values)))
	put32(buf[:], 60, uint32(len(def.enums)))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetBlob]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobID := u32At(buf[:], 0)
	kms := c.dev.kms
	kms.mu.Lock()
	blob, ok := kms.blobs[blobID]
	var data []byte
	if ok {
		data = append([]byte(nil), blob.data...)
	}
	kms.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	userLen := u32At(buf[:], 4)
	dataPtr := hostarch.Addr(u64At(buf[:], 8))
	if dataPtr != 0 && int(userLen) >= len(data) && len(data) > 0 {
		if _, err := io.CopyOut(ctx, dataPtr, data, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	put32(buf[:], 4, uint32(len(data)))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeCreatePropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCreateBlob]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	dataPtr := hostarch.Addr(u64At(buf[:], 0))
	length := u32At(buf[:], 8)
	if length == 0 || length > kmsMaxBlobSize {
		return linuxerr.EINVAL
	}
	data := make([]byte, length)
	if _, err := io.CopyIn(ctx, dataPtr, data, usermem.IOOpts{}); err != nil {
		return err
	}
	kms := c.dev.kms
	kms.mu.Lock()
	id := kms.allocObjIDLocked()
	kms.blobs[id] = &kmsBlob{id: id, data: data, owner: c}
	kms.mu.Unlock()

	put32(buf[:], 12, id)
	if err := copyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		kms.mu.Lock()
		delete(kms.blobs, id)
		kms.mu.Unlock()
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeDestroyPropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeDestroyBlob]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobID := u32At(buf[:], 0)
	kms := c.dev.kms
	kms.mu.Lock()
	blob, ok := kms.blobs[blobID]
	if !ok || blob.immutable || blob.owner != c {
		kms.mu.Unlock()
		return linuxerr.ENOENT
	}
	if blobID == kms.crtcModeID {
		blob.owner = nil
	} else {
		delete(kms.blobs, blobID)
	}
	kms.mu.Unlock()
	return nil
}

func (c *drmFD) ioctlModeObjGetProperties(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeObjGetProps]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	objID := u32At(buf[:], 20)
	objType := u32At(buf[:], 24)

	c.mu.Lock()
	atomicCap := c.atomic
	c.mu.Unlock()

	kms := c.dev.kms
	kms.mu.Lock()
	ids, vals, err := kms.objectPropsLocked(objID, objType, atomicCap)
	kms.mu.Unlock()
	if err != nil {
		return err
	}
	if err := copyOutPropPairs(ctx, io, hostarch.Addr(u64At(buf[:], 0)), hostarch.Addr(u64At(buf[:], 8)), u32At(buf[:], 16), ids, vals); err != nil {
		return err
	}
	put32(buf[:], 16, uint32(len(ids)))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeSetProperty(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeSetProperty]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.setSingleProperty(t, u32At(buf[:], 12), drmModeObjectConnector, u32At(buf[:], 8), u64At(buf[:], 0))
}

func (c *drmFD) ioctlModeObjSetProperty(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeObjSetProp]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.setSingleProperty(t, u32At(buf[:], 12), u32At(buf[:], 16), u32At(buf[:], 8), u64At(buf[:], 0))
}

func (c *drmFD) setSingleProperty(t *kernel.Task, objID, objType, propID uint32, val uint64) error {
	kms := c.dev.kms
	if err := kms.requireMaster(c); err != nil {
		return err
	}
	if objID == kmsConnectorID && (objType == drmModeObjectAny || objType == drmModeObjectConnector) {
		switch propID {
		case propConnDPMS:
			if val > 3 {
				return linuxerr.EINVAL
			}
			kms.mu.Lock()
			kms.dpms = val
			active := val == 0 && kms.crtcHasMode
			kms.crtcActive = active
			kms.mu.Unlock()
			return c.commitCurrentState(t, false, false, 0)
		case propConnLinkStatus:
			if val > 1 {
				return linuxerr.EINVAL
			}
			kms.mu.Lock()
			kms.linkStatus = val
			kms.mu.Unlock()
			return nil
		default:
			return linuxerr.EINVAL
		}
	}
	return linuxerr.EINVAL
}

func (c *drmFD) ioctlModeAddFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	width := u32At(buf[:], 4)
	height := u32At(buf[:], 8)
	pitch := u32At(buf[:], 12)
	bpp := u32At(buf[:], 16)
	depth := u32At(buf[:], 20)
	handle := u32At(buf[:], 24)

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
	put32(buf[:], 0, fbID)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeAddFB2(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd2]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	width := u32At(buf[:], 4)
	height := u32At(buf[:], 8)
	fmtFourcc := u32At(buf[:], 12)
	flags := u32At(buf[:], 16)
	if flags&^uint32(drmModeFBInterlaced|drmModeFBModifiers) != 0 {
		return linuxerr.EINVAL
	}
	var handles, pitches, offsets [4]uint32
	var mods [4]uint64
	for i := range 4 {
		handles[i] = u32At(buf[:], 20+i*4)
		pitches[i] = u32At(buf[:], 36+i*4)
		offsets[i] = u32At(buf[:], 52+i*4)
		mods[i] = u64At(buf[:], 72+i*8)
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
	put32(buf[:], 0, fbID)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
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
			bufKind = kmsBufKindVideoFrame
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
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.removeFB(u32At(buf[:], 0), false)
}

func (c *drmFD) ioctlModeCloseFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCloseFB]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 4) != 0 {
		return linuxerr.EINVAL
	}
	return c.removeFB(u32At(buf[:], 0), true)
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

func (c *drmFD) ioctlModeGetFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fbID := u32At(buf[:], 0)
	kms := c.dev.kms
	isMaster := kms.isMaster(c)
	kms.mu.Lock()
	fb, ok := kms.fbs[fbID]
	if ok && fb.obj != nil && isMaster {
		fb.obj.incRef()
	}
	kms.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	var handle uint32
	if isMaster && fb.obj != nil {
		c.mu.Lock()
		handle = c.allocHandleLocked(fb.obj, false, 0)
		c.mu.Unlock()
	}
	put32(buf[:], 4, fb.width)
	put32(buf[:], 8, fb.height)
	put32(buf[:], 12, fb.pitches[0])
	put32(buf[:], 16, 32)
	put32(buf[:], 20, 24)
	put32(buf[:], 24, handle)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetFB2(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBCmd2]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fbID := u32At(buf[:], 0)
	kms := c.dev.kms
	isMaster := kms.isMaster(c)
	kms.mu.Lock()
	fb, ok := kms.fbs[fbID]
	if ok && fb.obj != nil && isMaster {
		fb.obj.incRef()
	}
	kms.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	var handle uint32
	if isMaster && fb.obj != nil {
		c.mu.Lock()
		handle = c.allocHandleLocked(fb.obj, false, 0)
		c.mu.Unlock()
	}
	put32(buf[:], 4, fb.width)
	put32(buf[:], 8, fb.height)
	put32(buf[:], 12, fb.fourcc)
	put32(buf[:], 16, fb.flags|drmModeFBModifiers)
	for i := range 4 {
		if i < fb.numPlanes {
			put32(buf[:], 20+i*4, handle)
			put32(buf[:], 36+i*4, fb.pitches[i])
			put32(buf[:], 52+i*4, fb.offsets[i])
			put64(buf[:], 72+i*8, fb.modifier)
		} else {
			put32(buf[:], 20+i*4, 0)
			put32(buf[:], 36+i*4, 0)
			put32(buf[:], 52+i*4, 0)
			put64(buf[:], 72+i*8, 0)
		}
	}
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeCreateDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCreateDumb]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	height := u32At(buf[:], 0)
	width := u32At(buf[:], 4)
	bpp := u32At(buf[:], 8)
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

	put32(buf[:], 16, handle)
	put32(buf[:], 20, pitch)
	put64(buf[:], 24, obj.size)
	if err := copyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		c.mu.Lock()
		delete(c.handles, handle)
		c.mu.Unlock()
		obj.decRef()
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeMapDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeMapDumb]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	handle := u32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[handle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	put64(buf[:], 8, entry.mmapOffset)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeDestroyDumb(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeDestroyDumb]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	handle := u32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[handle]
	var releaseObj *gemObject
	if ok {
		entry.refCount--
		if entry.refCount == 0 {
			delete(c.handles, handle)
			releaseObj = entry.obj
		}
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	if releaseObj != nil {
		releaseObj.decRef()
	}
	return nil
}

func (c *drmFD) ioctlModeDirtyFB(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeFBDirtyCmd]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	fbID := u32At(buf[:], 0)
	numClips := u32At(buf[:], 12)
	clipsPtr := hostarch.Addr(u64At(buf[:], 16))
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
				x1: int32(u16At(raw, off+0)),
				y1: int32(u16At(raw, off+2)),
				x2: int32(u16At(raw, off+4)),
				y2: int32(u16At(raw, off+6)),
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

func (c *drmFD) ioctlWaitVBlank(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmWaitVBlank]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	reqType := u32At(buf[:], 0)
	reqSeq := uint64(u32At(buf[:], 4))
	signal := u64At(buf[:], 8)
	highCrtc := (reqType & drmVBlankHighCrtcMask) >> drmVBlankHighCrtcShift
	if highCrtc != 0 || reqType&drmVBlankSecondary != 0 {
		return linuxerr.EINVAL
	}

	kms := c.dev.kms
	kms.mu.Lock()
	curSeq := kms.vblankSeq
	curNs := kms.vblankNs
	target := reqSeq
	if reqType&drmVBlankTypesMask == drmVBlankRelative {
		target = curSeq + reqSeq
	} else if reqType&drmVBlankNextOnMiss != 0 && target <= curSeq {
		target = curSeq + 1
	}

	// Immediate reply if target already reached.
	if target <= curSeq {
		kms.mu.Unlock()
		if reqType&drmVBlankEvent != 0 {
			c.enqueueEvent(encodeEventVBlank(drmEventVBlank, signal, curSeq, curNs))
		}
		fillWaitVBlankReply(buf[:], curSeq, curNs)
		return copyOutStruct(t, io, addr, buf[:], usize)
	}

	host := kms.client
	if reqType&drmVBlankEvent != 0 {
		kms.vblankWaiters = append(kms.vblankWaiters, &kmsVBlankWaiter{
			targetSeq: target,
			client:    c,
			userData:  signal,
			eventType: drmEventVBlank,
		})
		kms.mu.Unlock()
		if host != nil {
			_ = host.waitVBlank(target)
		} else {
			kms.onVBlank(target, time.Now().UnixNano())
		}
		fillWaitVBlankReply(buf[:], target, curNs)
		return copyOutStruct(t, io, addr, buf[:], usize)
	}

	done := make(chan struct{})
	w := &kmsVBlankWaiter{targetSeq: target, done: done}
	kms.vblankWaiters = append(kms.vblankWaiters, w)
	kms.mu.Unlock()

	if host != nil {
		_ = host.waitVBlank(target)
	} else {
		kms.onVBlank(target, time.Now().UnixNano())
	}

	select {
	case <-done:
	default:
		if err := t.Block(done); err != nil {
			kms.mu.Lock()
			for i, item := range kms.vblankWaiters {
				if item == w {
					kms.vblankWaiters = slices.Delete(kms.vblankWaiters, i, i+1)
					break
				}
			}
			kms.mu.Unlock()
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
	fillWaitVBlankReply(buf[:], w.res.seq, w.res.tsNs)
	return copyOutStruct(t, io, addr, buf[:], usize)
}

func fillWaitVBlankReply(buf []byte, seq uint64, tsNs int64) {
	if tsNs < 0 {
		tsNs = 0
	}
	put32(buf, 0, 0)
	put32(buf, 4, uint32(seq))
	put64(buf, 8, uint64(tsNs/1_000_000_000))
	put64(buf, 16, uint64((tsNs%1_000_000_000)/1_000))
}

func (c *drmFD) ioctlCrtcGetSequence(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmCrtcGetSequence]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 0) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	active := uint32(0)
	if kms.crtcActive {
		active = 1
	}
	seq := kms.vblankSeq
	tsNs := kms.vblankNs
	kms.mu.Unlock()

	put32(buf[:], 4, active)
	put64(buf[:], 8, seq)
	put64(buf[:], 16, uint64(tsNs))
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlCrtcQueueSequence(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmCrtcQueueSequence]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 0) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	flags := u32At(buf[:], 4)
	if flags&^uint32(drmCrtcSequenceRelative|drmCrtcSequenceNextOnMiss) != 0 {
		return linuxerr.EINVAL
	}
	reqSeq := u64At(buf[:], 8)
	userData := u64At(buf[:], 16)

	kms := c.dev.kms
	kms.mu.Lock()
	curSeq := kms.vblankSeq
	curNs := kms.vblankNs
	target := reqSeq
	if flags&drmCrtcSequenceRelative != 0 {
		target = curSeq + reqSeq
	} else if flags&drmCrtcSequenceNextOnMiss != 0 && target <= curSeq {
		target = curSeq + 1
	}
	if target <= curSeq {
		kms.mu.Unlock()
		c.enqueueEvent(encodeEventCrtcSequence(userData, curSeq, curNs))
		put64(buf[:], 8, curSeq)
		return copyOutStruct(ctx, io, addr, buf[:], usize)
	}
	kms.vblankWaiters = append(kms.vblankWaiters, &kmsVBlankWaiter{
		targetSeq: target,
		client:    c,
		userData:  userData,
		eventType: drmEventCrtcSequence,
	})
	host := kms.client
	kms.mu.Unlock()
	if host != nil {
		_ = host.waitVBlank(target)
	} else {
		kms.onVBlank(target, time.Now().UnixNano())
	}
	put64(buf[:], 8, target)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

// Property enumeration helpers.
func (s *kmsState) connectorPropsLocked(atomicCap bool) ([]uint32, []uint64) {
	ids := make([]uint32, 0, 6)
	vals := make([]uint64, 0, 6)
	add := func(id uint32, v uint64) {
		if !atomicCap && kmsPropertyDefs[id].flags&drmModePropAtomic != 0 {
			return
		}
		ids = append(ids, id)
		vals = append(vals, v)
	}
	add(propConnCrtcID, uint64(s.connCrtcID))
	add(propConnDPMS, s.dpms)
	add(propConnEDID, uint64(s.edidBlobID))
	add(propConnLinkStatus, s.linkStatus)
	add(propConnNonDesktop, 0)
	add(propConnPanelOrientation, 0)
	return ids, vals
}

func (s *kmsState) crtcPropsLocked(atomicCap bool) ([]uint32, []uint64) {
	if !atomicCap {
		return nil, nil
	}
	active := uint64(0)
	if s.crtcActive {
		active = 1
	}
	return []uint32{propCrtcActive, propCrtcModeID, propCrtcOutFencePtr},
		[]uint64{active, uint64(s.crtcModeID), 0}
}

func (s *kmsState) planePropsLocked(idx int, atomicCap bool) ([]uint32, []uint64) {
	p := &s.planes[idx]
	ids := make([]uint32, 0, 18)
	vals := make([]uint64, 0, 18)
	add := func(id uint32, v uint64) {
		if !atomicCap && kmsPropertyDefs[id].flags&drmModePropAtomic != 0 {
			return
		}
		ids = append(ids, id)
		vals = append(vals, v)
	}
	add(propPlaneType, uint64(p.planeType))
	add(propPlaneFbID, uint64(p.fbID))
	add(propPlaneCrtcID, uint64(p.crtcID))
	add(propPlaneSrcX, uint64(p.srcX))
	add(propPlaneSrcY, uint64(p.srcY))
	add(propPlaneSrcW, uint64(p.srcW))
	add(propPlaneSrcH, uint64(p.srcH))
	add(propPlaneCrtcX, uint64(int64(p.crtcX)))
	add(propPlaneCrtcY, uint64(int64(p.crtcY)))
	add(propPlaneCrtcW, uint64(p.crtcW))
	add(propPlaneCrtcH, uint64(p.crtcH))
	add(propPlaneInFormats, uint64(p.inFormatsBlobID))
	add(propPlaneInFenceFD, ^uint64(0))
	add(propPlaneFbDamageClips, uint64(p.damageBlobID))
	add(p.zposPropID, uint64(p.index))
	if p.planeType == drmPlaneTypeOverlay || p.planeType == drmPlaneTypeCursor {
		add(propPlaneAlpha, uint64(p.alpha))
		add(propPlanePixelBlendMode, uint64(p.blendMode))
	}
	if p.planeType == drmPlaneTypeCursor {
		add(propPlaneHotspotX, uint64(int64(p.hotspotX)))
		add(propPlaneHotspotY, uint64(int64(p.hotspotY)))
	}
	return ids, vals
}

func (s *kmsState) objectPropsLocked(objID, objType uint32, atomicCap bool) ([]uint32, []uint64, error) {
	switch objID {
	case kmsConnectorID:
		if objType != drmModeObjectAny && objType != drmModeObjectConnector {
			return nil, nil, linuxerr.ENOENT
		}
		ids, vals := s.connectorPropsLocked(atomicCap)
		return ids, vals, nil
	case kmsCrtcID:
		if objType != drmModeObjectAny && objType != drmModeObjectCrtc {
			return nil, nil, linuxerr.ENOENT
		}
		ids, vals := s.crtcPropsLocked(atomicCap)
		return ids, vals, nil
	default:
		if idx, ok := planeIndexByID(objID); ok {
			if objType != drmModeObjectAny && objType != drmModeObjectPlane {
				return nil, nil, linuxerr.ENOENT
			}
			ids, vals := s.planePropsLocked(idx, atomicCap)
			return ids, vals, nil
		}
		return nil, nil, linuxerr.ENOENT
	}
}

func planeIndexByID(id uint32) (int, bool) {
	if id < kmsPlaneBaseID || id >= kmsPlaneBaseID+kmsNumPlanes {
		return 0, false
	}
	return int(id - kmsPlaneBaseID), true
}

func copyOutU32List(ctx context.Context, io usermem.IO, ptr hostarch.Addr, userCount uint32, vals []uint32) error {
	if ptr == 0 || len(vals) == 0 || int(userCount) < len(vals) {
		return nil
	}
	raw := make([]byte, len(vals)*4)
	for i, v := range vals {
		put32(raw, i*4, v)
	}
	_, err := io.CopyOut(ctx, ptr, raw, usermem.IOOpts{})
	return err
}

func copyOutPropPairs(ctx context.Context, io usermem.IO, idsPtr, valsPtr hostarch.Addr, userCount uint32, ids []uint32, vals []uint64) error {
	if len(ids) == 0 || int(userCount) < len(ids) {
		return nil
	}
	if idsPtr != 0 {
		rawIDs := make([]byte, len(ids)*4)
		for i, id := range ids {
			put32(rawIDs, i*4, id)
		}
		if _, err := io.CopyOut(ctx, idsPtr, rawIDs, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if valsPtr != 0 {
		rawVals := make([]byte, len(vals)*8)
		for i, v := range vals {
			put64(rawVals, i*8, v)
		}
		if _, err := io.CopyOut(ctx, valsPtr, rawVals, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	return nil
}
