//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (c *drmFD) ioctlWaitVBlank(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmWaitVBlank]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	reqType := hostdev.U32At(buf[:], 0)
	reqSeq := uint64(hostdev.U32At(buf[:], 4))
	signal := hostdev.U64At(buf[:], 8)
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
		return hostdev.CopyOutStruct(t, io, addr, buf[:], usize)
	}

	host := kms.client
	if reqType&drmVBlankEvent != 0 {
		w := &kmsVBlankWaiter{
			targetSeq: target,
			client:    c,
			userData:  signal,
			eventType: drmEventVBlank,
		}
		kms.vblankWaiters = append(kms.vblankWaiters, w)
		if host != nil {
			kms.noteVBlankArmedLocked(curSeq, target)
		}
		kms.mu.Unlock()
		if host != nil {
			if err := host.waitVBlank(target); err != nil {
				kms.removeVBlankWaiter(w)
				return err
			}
		} else {
			kms.onVBlank(target, 0)
		}
		fillWaitVBlankReply(buf[:], target, curNs)
		return hostdev.CopyOutStruct(t, io, addr, buf[:], usize)
	}

	done := make(chan struct{})
	w := &kmsVBlankWaiter{targetSeq: target, done: done}
	kms.vblankWaiters = append(kms.vblankWaiters, w)
	if host != nil {
		kms.noteVBlankArmedLocked(curSeq, target)
	}
	kms.mu.Unlock()

	if host != nil {
		if err := host.waitVBlank(target); err != nil {
			kms.removeVBlankWaiter(w)
			return err
		}
	} else {
		kms.onVBlank(target, 0)
	}

	select {
	case <-done:
	default:
		if err := t.Block(done); err != nil {
			kms.removeVBlankWaiter(w)
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
	fillWaitVBlankReply(buf[:], w.res.seq, w.res.tsNs)
	return hostdev.CopyOutStruct(t, io, addr, buf[:], usize)
}

func fillWaitVBlankReply(buf []byte, seq uint64, tsNs int64) {
	if tsNs < 0 {
		tsNs = 0
	}
	hostdev.Put32(buf, 0, 0)
	hostdev.Put32(buf, 4, uint32(seq))
	hostdev.Put64(buf, 8, uint64(tsNs/1_000_000_000))
	hostdev.Put64(buf, 16, uint64((tsNs%1_000_000_000)/1_000))
}

func (c *drmFD) ioctlCrtcGetSequence(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmCrtcGetSequence]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != kmsCrtcID {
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

	hostdev.Put32(buf[:], 4, active)
	hostdev.Put64(buf[:], 8, seq)
	hostdev.Put64(buf[:], 16, uint64(tsNs))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlCrtcQueueSequence(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmCrtcQueueSequence]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	flags := hostdev.U32At(buf[:], 4)
	if flags&^uint32(drmCrtcSequenceRelative|drmCrtcSequenceNextOnMiss) != 0 {
		return linuxerr.EINVAL
	}
	reqSeq := hostdev.U64At(buf[:], 8)
	userData := hostdev.U64At(buf[:], 16)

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
		hostdev.Put64(buf[:], 8, curSeq)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
	}
	w := &kmsVBlankWaiter{
		targetSeq: target,
		client:    c,
		userData:  userData,
		eventType: drmEventCrtcSequence,
	}
	kms.vblankWaiters = append(kms.vblankWaiters, w)
	host := kms.client
	if host != nil {
		kms.noteVBlankArmedLocked(curSeq, target)
	}
	kms.mu.Unlock()
	if host != nil {
		if err := host.waitVBlank(target); err != nil {
			kms.removeVBlankWaiter(w)
			return err
		}
	} else {
		kms.onVBlank(target, 0)
	}
	hostdev.Put64(buf[:], 8, target)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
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
		hostdev.Put32(raw, i*4, v)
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
			hostdev.Put32(rawIDs, i*4, id)
		}
		if _, err := io.CopyOut(ctx, idsPtr, rawIDs, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	if valsPtr != 0 {
		rawVals := make([]byte, len(vals)*8)
		for i, v := range vals {
			hostdev.Put64(rawVals, i*8, v)
		}
		if _, err := io.CopyOut(ctx, valsPtr, rawVals, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	return nil
}
