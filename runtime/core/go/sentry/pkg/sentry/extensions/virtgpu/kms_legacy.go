//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

// Legacy KMS commit ioctls built on top of the unified commit path.
func (c *drmFD) ioctlModeSetCrtc(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeCrtc]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 12) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	countConns := hostdev.U32At(buf[:], 8)
	connsPtr := hostarch.Addr(hostdev.U64At(buf[:], 0))
	if countConns > 0 {
		ids, err := readU32Array(t, io, connsPtr, countConns)
		if err != nil {
			return err
		}
		if len(ids) != 1 || ids[0] != kmsConnectorID {
			return linuxerr.EINVAL
		}
	}
	fbID := hostdev.U32At(buf[:], 16)
	x := hostdev.U32At(buf[:], 20)
	y := hostdev.U32At(buf[:], 24)
	modeValid := hostdev.U32At(buf[:], 32) != 0

	var modeBytes []byte
	var modeW, modeH uint32
	if fbID != 0 && modeValid {
		modeBytes = make([]byte, sizeDrmModeInfo)
		copy(modeBytes, buf[36:36+sizeDrmModeInfo])
		modeW = uint32(hostdev.U16At(modeBytes, 4))
		modeH = uint32(hostdev.U16At(modeBytes, 14))
		if modeW == 0 || modeH == 0 {
			return linuxerr.EINVAL
		}
	}

	var createdBlobID uint32
	err := c.executeCommit(t, io, commitOpts{allowModeset: true}, func(kms *kmsState, cand *atomicCandidate) error {
		if fbID == 0 || !modeValid {
			cand.crtcActive = false
			cand.connCrtcID = 0
			cand.crtcHasMode = false
			cand.crtcModeID = 0
			cand.planes[kmsPlanePrimary].fbID = 0
			cand.planes[kmsPlanePrimary].crtcID = 0
			return nil
		}
		fb, ok := kms.fbs[fbID]
		if !ok {
			return linuxerr.ENOENT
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
		return nil
	})
	if err != nil && createdBlobID != 0 {
		kms := c.dev.kms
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
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	fbID := hostdev.U32At(buf[:], 4)
	flags := hostdev.U32At(buf[:], 8)
	userData := hostdev.U64At(buf[:], 16)
	if flags&drmModePageFlipAsync != 0 || flags&(drmModePageFlipTargetAbsolute|drmModePageFlipTargetRelative) != 0 {
		return linuxerr.EINVAL
	}

	return c.executeCommit(t, io, commitOpts{
		nonblock:  true,
		wantEvent: flags&drmModePageFlipEvent != 0,
		userData:  userData,
	}, func(kms *kmsState, cand *atomicCandidate) error {
		if !kms.crtcActive {
			return linuxerr.EINVAL
		}
		fb, ok := kms.fbs[fbID]
		if !ok {
			return linuxerr.ENOENT
		}
		p := &cand.planes[kmsPlanePrimary]
		p.fbID = fb.id
		p.crtcID = kmsCrtcID
		if p.srcW == 0 {
			p.srcW = fb.width << 16
			p.srcH = fb.height << 16
			p.crtcW = fb.width
			p.crtcH = fb.height
		}
		return nil
	})
}

func (c *drmFD) ioctlModeSetPlane(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeSetPlane]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	idx, ok := planeIndexByID(hostdev.U32At(buf[:], 0))
	if !ok {
		return linuxerr.ENOENT
	}
	crtcID := hostdev.U32At(buf[:], 4)
	fbID := hostdev.U32At(buf[:], 8)
	if fbID != 0 && crtcID != kmsCrtcID {
		return linuxerr.EINVAL
	}
	return c.executeCommit(t, io, commitOpts{}, func(_ *kmsState, cand *atomicCandidate) error {
		p := &cand.planes[idx]
		if fbID == 0 {
			p.fbID = 0
			p.crtcID = 0
		} else {
			p.fbID = fbID
			p.crtcID = crtcID
			p.crtcX = int32(hostdev.U32At(buf[:], 16))
			p.crtcY = int32(hostdev.U32At(buf[:], 20))
			p.crtcW = hostdev.U32At(buf[:], 24)
			p.crtcH = hostdev.U32At(buf[:], 28)
			p.srcX = hostdev.U32At(buf[:], 32)
			p.srcY = hostdev.U32At(buf[:], 36)
			// Note Linux UAPI order: src_h at offset 40, src_w at offset 44.
			p.srcH = hostdev.U32At(buf[:], 40)
			p.srcW = hostdev.U32At(buf[:], 44)
		}
		return nil
	})
}

func (c *drmFD) ioctlModeCursor(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, withHotspot bool) error {
	var buf [sizeDrmModeCursor2]byte
	want := sizeDrmModeCursor
	if withHotspot {
		want = sizeDrmModeCursor2
	}
	if err := hostdev.CopyInStruct(t, io, addr, buf[:want], usize); err != nil {
		return err
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	flags := hostdev.U32At(buf[:], 0)
	if hostdev.U32At(buf[:], 4) != kmsCrtcID {
		return linuxerr.ENOENT
	}
	x := int32(hostdev.U32At(buf[:], 8))
	y := int32(hostdev.U32At(buf[:], 12))
	w := hostdev.U32At(buf[:], 16)
	h := hostdev.U32At(buf[:], 20)
	handle := hostdev.U32At(buf[:], 24)
	var hotX, hotY int32
	if withHotspot {
		hotX = int32(hostdev.U32At(buf[:], 28))
		hotY = int32(hostdev.U32At(buf[:], 32))
	}

	// Serialize legacy cursor BO replacement with commit so concurrent callers
	// cannot swap c.legacyCursorFB out of commit order and delete the live FB.
	c.cursorMu.Lock()
	defer c.cursorMu.Unlock()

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

	err := c.executeCommit(t, io, commitOpts{}, func(_ *kmsState, cand *atomicCandidate) error {
		p := &cand.planes[kmsPlaneCursor]
		if flags&drmModeCursorBO != 0 {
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
		return nil
	})
	if err != nil {
		if newFB != 0 {
			_ = c.removeFB(newFB, false)
		}
		return err
	}
	if flags&drmModeCursorBO != 0 {
		c.mu.Lock()
		oldFB := c.legacyCursorFB
		c.legacyCursorFB = newFB
		c.mu.Unlock()
		if oldFB != 0 && oldFB != newFB {
			_ = c.removeFB(oldFB, false)
		}
	}
	return nil
}
