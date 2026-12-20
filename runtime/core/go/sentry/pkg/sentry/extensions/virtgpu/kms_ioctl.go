//go:build linux || android

package virtgpu

import (
	"bytes"
	"slices"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (*drmFD) ioctlGetUnique(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmUnique]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	const uniqueName = "platform:virtio_gpu"
	if err := copyDRMString(ctx, io, buf[:], 0, 8, uniqueName); err != nil {
		return err
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlGetMagic(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmAuth]byte
	hostdev.Put32(buf[:], 0, c.dev.kms.getMagic(c))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlAuthMagic(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmAuth]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.dev.kms.authMagic(c, hostdev.U32At(buf[:], 0))
}

func (c *drmFD) ioctlSetClientCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSetClientCap]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	capID := hostdev.U64At(buf[:], 0)
	val := hostdev.U64At(buf[:], 8)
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
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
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

	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), hostdev.U32At(buf[:], 32), fbIDs); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 8)), hostdev.U32At(buf[:], 36), crtcs); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 16)), hostdev.U32At(buf[:], 40), conns); err != nil {
		return err
	}
	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 24)), hostdev.U32At(buf[:], 44), encs); err != nil {
		return err
	}
	hostdev.Put32(buf[:], 32, uint32(len(fbIDs)))
	hostdev.Put32(buf[:], 36, uint32(len(crtcs)))
	hostdev.Put32(buf[:], 40, uint32(len(conns)))
	hostdev.Put32(buf[:], 44, uint32(len(encs)))
	hostdev.Put32(buf[:], 48, 1)
	hostdev.Put32(buf[:], 52, kmsMaxDim)
	hostdev.Put32(buf[:], 56, 1)
	hostdev.Put32(buf[:], 60, kmsMaxDim)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetCrtc(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCrtc]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 12) != kmsCrtcID {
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

	hostdev.Put32(buf[:], 16, fbID)
	hostdev.Put32(buf[:], 20, srcX)
	hostdev.Put32(buf[:], 24, srcY)
	hostdev.Put32(buf[:], 28, 0) // gamma_size
	hostdev.Put32(buf[:], 32, modeValid)
	copy(buf[36:36+sizeDrmModeInfo], mode[:])
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetEncoder(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetEncoder]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != kmsEncoderID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	crtcID := kms.connCrtcID
	kms.mu.Unlock()

	hostdev.Put32(buf[:], 4, drmModeEncoderDSI)
	hostdev.Put32(buf[:], 8, crtcID)
	hostdev.Put32(buf[:], 12, 1) // possible_crtcs bit 0
	hostdev.Put32(buf[:], 16, 1) // possible_clones
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetConnector(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetConnector]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 48) != kmsConnectorID {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	// Forced probe (count_modes == 0): refresh latest host display info.
	if hostdev.U32At(buf[:], 32) == 0 {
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
	modes := slices.Clone(kms.modes)
	mmW, mmH := kms.display.mmWidth, kms.display.mmHeight
	encID := uint32(0)
	if kms.connCrtcID != 0 {
		encID = kmsEncoderID
	}
	propIDs, propVals := kms.connectorPropsLocked(atomicCap)
	kms.mu.Unlock()

	encs := []uint32{kmsEncoderID}
	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), hostdev.U32At(buf[:], 40), encs); err != nil {
		return err
	}
	if modesPtr := hostarch.Addr(hostdev.U64At(buf[:], 8)); modesPtr != 0 && int(hostdev.U32At(buf[:], 32)) >= len(modes) && len(modes) > 0 {
		raw := make([]byte, len(modes)*sizeDrmModeInfo)
		for i := range modes {
			copy(raw[i*sizeDrmModeInfo:], modes[i][:])
		}
		if _, err := io.CopyOut(ctx, modesPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if err := copyOutPropPairs(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 16)), hostarch.Addr(hostdev.U64At(buf[:], 24)), hostdev.U32At(buf[:], 36), propIDs, propVals); err != nil {
		return err
	}

	hostdev.Put32(buf[:], 32, uint32(len(modes)))
	hostdev.Put32(buf[:], 36, uint32(len(propIDs)))
	hostdev.Put32(buf[:], 40, uint32(len(encs)))
	hostdev.Put32(buf[:], 44, encID)
	hostdev.Put32(buf[:], 52, drmModeConnectorDSI)
	hostdev.Put32(buf[:], 56, 1) // connector_type_id -> DSI-1
	hostdev.Put32(buf[:], 60, drmConnectorConnected)
	hostdev.Put32(buf[:], 64, mmW)
	hostdev.Put32(buf[:], 68, mmH)
	hostdev.Put32(buf[:], 72, drmSubpixelUnknown)
	hostdev.Put32(buf[:], 76, 0)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPlaneResources(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetPlaneRes]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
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

	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), hostdev.U32At(buf[:], 8), ids); err != nil {
		return err
	}
	hostdev.Put32(buf[:], 8, uint32(len(ids)))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPlane(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetPlane]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	planeID := hostdev.U32At(buf[:], 0)
	idx, ok := planeIndexByID(planeID)
	if !ok {
		return linuxerr.ENOENT
	}
	kms := c.dev.kms
	kms.mu.Lock()
	p := kms.planes[idx]
	fmts := slices.Clone(p.formats)
	kms.mu.Unlock()

	if err := copyOutU32List(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 24)), hostdev.U32At(buf[:], 20), fmts); err != nil {
		return err
	}
	hostdev.Put32(buf[:], 4, p.crtcID)
	hostdev.Put32(buf[:], 8, p.fbID)
	hostdev.Put32(buf[:], 12, 1) // possible_crtcs bit 0
	hostdev.Put32(buf[:], 16, 0) // gamma_size
	hostdev.Put32(buf[:], 20, uint32(len(fmts)))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (*drmFD) ioctlModeGetProperty(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetProperty]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	def, ok := kmsPropertyDefs[hostdev.U32At(buf[:], 16)]
	if !ok {
		return linuxerr.ENOENT
	}
	valsPtr := hostarch.Addr(hostdev.U64At(buf[:], 0))
	enumsPtr := hostarch.Addr(hostdev.U64At(buf[:], 8))
	userVals := hostdev.U32At(buf[:], 56)
	userEnums := hostdev.U32At(buf[:], 60)

	if len(def.values) > 0 && valsPtr != 0 && int(userVals) >= len(def.values) {
		raw := make([]byte, len(def.values)*8)
		for i, v := range def.values {
			hostdev.Put64(raw, i*8, v)
		}
		if _, err := io.CopyOut(ctx, valsPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if len(def.enums) > 0 && enumsPtr != 0 && int(userEnums) >= len(def.enums) {
		raw := make([]byte, len(def.enums)*sizeDrmModePropEnum)
		for i, e := range def.enums {
			off := i * sizeDrmModePropEnum
			hostdev.Put64(raw, off, e.val)
			copy(raw[off+8:off+39], e.name)
		}
		if _, err := io.CopyOut(ctx, enumsPtr, raw, usermem.IOOpts{}); err != nil {
			return err
		}
	}

	hostdev.Put32(buf[:], 20, def.flags)
	clear(buf[24:56])
	copy(buf[24:55], def.name)
	hostdev.Put32(buf[:], 56, uint32(len(def.values)))
	hostdev.Put32(buf[:], 60, uint32(len(def.enums)))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeGetPropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeGetBlob]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobID := hostdev.U32At(buf[:], 0)
	kms := c.dev.kms
	kms.mu.Lock()
	blob, ok := kms.blobs[blobID]
	var data []byte
	if ok {
		data = bytes.Clone(blob.data)
	}
	kms.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	userLen := hostdev.U32At(buf[:], 4)
	dataPtr := hostarch.Addr(hostdev.U64At(buf[:], 8))
	if dataPtr != 0 && int(userLen) >= len(data) && len(data) > 0 {
		if _, err := io.CopyOut(ctx, dataPtr, data, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	hostdev.Put32(buf[:], 4, uint32(len(data)))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeCreatePropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCreateBlob]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	dataPtr := hostarch.Addr(hostdev.U64At(buf[:], 0))
	length := hostdev.U32At(buf[:], 8)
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

	hostdev.Put32(buf[:], 12, id)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		kms.mu.Lock()
		delete(kms.blobs, id)
		kms.mu.Unlock()
		return err
	}
	return nil
}

func (c *drmFD) ioctlModeDestroyPropBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeDestroyBlob]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobID := hostdev.U32At(buf[:], 0)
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
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	objID := hostdev.U32At(buf[:], 20)
	objType := hostdev.U32At(buf[:], 24)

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
	if err := copyOutPropPairs(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 0)), hostarch.Addr(hostdev.U64At(buf[:], 8)), hostdev.U32At(buf[:], 16), ids, vals); err != nil {
		return err
	}
	hostdev.Put32(buf[:], 16, uint32(len(ids)))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlModeSetProperty(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeSetProperty]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.setSingleProperty(t, hostdev.U32At(buf[:], 12), drmModeObjectConnector, hostdev.U32At(buf[:], 8), hostdev.U64At(buf[:], 0))
}

func (c *drmFD) ioctlModeObjSetProperty(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeObjSetProp]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	return c.setSingleProperty(t, hostdev.U32At(buf[:], 12), hostdev.U32At(buf[:], 16), hostdev.U32At(buf[:], 8), hostdev.U64At(buf[:], 0))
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
			return c.executeCommit(t, nil, commitOpts{allowModeset: true}, func(_ *kmsState, cand *atomicCandidate) error {
				cand.dpms = val
				cand.crtcActive = val == 0 && cand.crtcHasMode
				return nil
			})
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
