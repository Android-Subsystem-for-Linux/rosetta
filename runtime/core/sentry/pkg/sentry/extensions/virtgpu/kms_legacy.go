//go:build linux || android

package virtgpu

import (
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

// Legacy KMS commit ioctls built on top of the unified commit path.
func (c *drmFD) ioctlModeSetCrtc(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCrtc]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	if u32At(buf[:], 12) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	countConns := u32At(buf[:], 8)
	connsPtr := hostarch.Addr(u64At(buf[:], 0))
	if countConns > 0 {
		ids, err := readU32Array(t, io, connsPtr, countConns)
		if err != nil {
			return err
		}
		if len(ids) != 1 || ids[0] != kmsConnectorID {
			return linuxerr.EINVAL
		}
	}
	fbID := u32At(buf[:], 16)
	x := u32At(buf[:], 20)
	y := u32At(buf[:], 24)
	modeValid := u32At(buf[:], 32) != 0

	kms := c.dev.kms
	kms.mu.Lock()
	cand := kms.cloneCandidateLocked()
	var createdBlobID uint32
	if fbID == 0 || !modeValid {
		cand.crtcActive = false
		cand.connCrtcID = 0
		cand.crtcHasMode = false
		cand.crtcModeID = 0
		cand.planes[kmsPlanePrimary].fbID = 0
		cand.planes[kmsPlanePrimary].crtcID = 0
	} else {
		fb, ok := kms.fbs[fbID]
		if !ok {
			kms.mu.Unlock()
			return linuxerr.ENOENT
		}
		modeBytes := make([]byte, sizeDrmModeInfo)
		copy(modeBytes, buf[36:36+sizeDrmModeInfo])
		modeW := uint32(u16At(modeBytes, 4))
		modeH := uint32(u16At(modeBytes, 14))
		if modeW == 0 || modeH == 0 {
			kms.mu.Unlock()
			return linuxerr.EINVAL
		}
		blobID := kms.allocObjIDLocked()
		kms.blobs[blobID] = &kmsBlob{id: blobID, data: modeBytes}
		createdBlobID = blobID
		cand.crtcActive = true
		cand.connCrtcID = kmsCrtcID
		cand.dpms = 0
		cand.crtcModeID = blobID
		copy(cand.crtcMode[:], modeBytes)
		cand.crtcHasMode = true
		p := &cand.planes[kmsPlanePrimary]
		p.fbID = fb.id
		p.crtcID = kmsCrtcID
		p.srcX = x << 16
		p.srcY = y << 16
		p.srcW = min(fb.width, modeW) << 16
		p.srcH = min(fb.height, modeH) << 16
		p.crtcX = 0
		p.crtcY = 0
		p.crtcW = modeW
		p.crtcH = modeH
	}
	kms.mu.Unlock()
	err := c.executeCommit(t, io, &cand, commitOpts{allowModeset: true})
	if err != nil && createdBlobID != 0 {
		kms.mu.Lock()
		if kms.crtcModeID != createdBlobID {
			delete(kms.blobs, createdBlobID)
		}
		kms.mu.Unlock()
	}
	return err
}

func (c *drmFD) ioctlModePageFlip(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModePageFlip]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	if u32At(buf[:], 0) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	fbID := u32At(buf[:], 4)
	flags := u32At(buf[:], 8)
	userData := u64At(buf[:], 16)
	if flags&drmModePageFlipAsync != 0 || flags&(drmModePageFlipTargetAbsolute|drmModePageFlipTargetRelative) != 0 {
		return linuxerr.EINVAL
	}

	kms := c.dev.kms
	kms.mu.Lock()
	if !kms.crtcActive {
		kms.mu.Unlock()
		return linuxerr.EINVAL
	}
	fb, ok := kms.fbs[fbID]
	if !ok {
		kms.mu.Unlock()
		return linuxerr.ENOENT
	}
	cand := kms.cloneCandidateLocked()
	p := &cand.planes[kmsPlanePrimary]
	p.fbID = fb.id
	p.crtcID = kmsCrtcID
	if p.srcW == 0 {
		p.srcW = fb.width << 16
		p.srcH = fb.height << 16
		p.crtcW = fb.width
		p.crtcH = fb.height
	}
	kms.mu.Unlock()

	return c.executeCommit(t, io, &cand, commitOpts{
		nonblock:  true,
		wantEvent: flags&drmModePageFlipEvent != 0,
		userData:  userData,
	})
}

func (c *drmFD) ioctlModeSetPlane(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeSetPlane]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	idx, ok := planeIndexByID(u32At(buf[:], 0))
	if !ok {
		return linuxerr.ENOENT
	}
	crtcID := u32At(buf[:], 4)
	fbID := u32At(buf[:], 8)
	kms := c.dev.kms
	kms.mu.Lock()
	cand := kms.cloneCandidateLocked()
	p := &cand.planes[idx]
	if fbID == 0 {
		p.fbID = 0
		p.crtcID = 0
	} else {
		if crtcID != kmsCrtcID {
			kms.mu.Unlock()
			return linuxerr.EINVAL
		}
		p.fbID = fbID
		p.crtcID = crtcID
		p.crtcX = int32(u32At(buf[:], 16))
		p.crtcY = int32(u32At(buf[:], 20))
		p.crtcW = u32At(buf[:], 24)
		p.crtcH = u32At(buf[:], 28)
		p.srcX = u32At(buf[:], 32)
		p.srcY = u32At(buf[:], 36)
		// Note Linux UAPI order: src_h at offset 40, src_w at offset 44.
		p.srcH = u32At(buf[:], 40)
		p.srcW = u32At(buf[:], 44)
	}
	if _, err := kms.validateCandidateLocked(&cand, true); err != nil {
		kms.mu.Unlock()
		return err
	}
	kms.mu.Unlock()
	return c.executeCommit(t, io, &cand, commitOpts{})
}

func (c *drmFD) ioctlModeCursor(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, withHotspot bool) error {
	var buf [sizeDrmModeCursor2]byte
	want := sizeDrmModeCursor
	if withHotspot {
		want = sizeDrmModeCursor2
	}
	if err := copyInStruct(t, io, addr, buf[:want], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	if u32At(buf[:], 4) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	x := int32(u32At(buf[:], 8))
	y := int32(u32At(buf[:], 12))
	w := u32At(buf[:], 16)
	h := u32At(buf[:], 20)
	handle := u32At(buf[:], 24)
	var hotX, hotY int32
	if withHotspot {
		hotX = int32(u32At(buf[:], 28))
		hotY = int32(u32At(buf[:], 32))
	}

	var newFB uint32
	if flags&drmModeCursorBO != 0 && handle != 0 {
		if w == 0 || h == 0 || w > kmsCursorDim || h > kmsCursorDim {
			return linuxerr.EINVAL
		}
		var err error
		newFB, err = c.createFB(w, h, drmFormatARGB8888, 0, [4]uint32{handle}, [4]uint32{w * 4}, [4]uint32{0}, drmFormatModLinear)
		if err != nil {
			return err
		}
	}

	kms := c.dev.kms
	kms.mu.Lock()
	cand := kms.cloneCandidateLocked()
	p := &cand.planes[kmsPlaneCursor]
	oldFB := uint32(0)
	if flags&drmModeCursorBO != 0 {
		if c.legacyCursorFB != 0 && c.legacyCursorFB != newFB {
			oldFB = c.legacyCursorFB
		}
		c.legacyCursorFB = newFB
		if newFB == 0 {
			p.fbID = 0
			p.crtcID = 0
		} else {
			p.fbID = newFB
			p.crtcID = kmsCrtcID
			p.srcX = 0
			p.srcY = 0
			p.srcW = w << 16
			p.srcH = h << 16
			p.crtcW = w
			p.crtcH = h
			p.hotspotX = hotX
			p.hotspotY = hotY
		}
	}
	if flags&drmModeCursorMove != 0 {
		p.crtcX = x - p.hotspotX
		p.crtcY = y - p.hotspotY
	}
	kms.mu.Unlock()

	err := c.executeCommit(t, io, &cand, commitOpts{})
	if oldFB != 0 {
		_ = c.removeFB(oldFB, false)
	}
	return err
}
