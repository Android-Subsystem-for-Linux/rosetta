//go:build linux || android

package virtgpu

import (
	"slices"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

type atomicCandidate struct {
	connCrtcID         uint32
	dpms               uint64
	linkStatus         uint64
	linkStatusExplicit bool
	crtcActive         bool
	crtcModeID         uint32
	crtcMode           [sizeDrmModeInfo]byte
	crtcHasMode        bool
	planes             [kmsNumPlanes]kmsPlaneState

	inFenceFDs  [kmsNumPlanes]int32
	outFencePtr hostarch.Addr
}

func (s *kmsState) cloneCandidateLocked() atomicCandidate {
	cand := atomicCandidate{
		connCrtcID:  s.connCrtcID,
		dpms:        s.dpms,
		linkStatus:  s.linkStatus,
		crtcActive:  s.crtcActive,
		crtcModeID:  s.crtcModeID,
		crtcMode:    s.crtcMode,
		crtcHasMode: s.crtcHasMode,
		planes:      s.planes,
	}
	for i := range kmsNumPlanes {
		cand.inFenceFDs[i] = -1
		// Damage clips are per-commit in Linux DRM; clear stale blob IDs unless set.
		cand.planes[i].damageBlobID = 0
	}
	return cand
}

func (c *drmFD) ioctlModeAtomic(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmModeAtomic]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	countObjs := u32At(buf[:], 4)
	if flags&^uint32(drmModeAtomicValidFlags) != 0 || flags&drmModePageFlipAsync != 0 {
		return linuxerr.EINVAL
	}
	if u64At(buf[:], 40) != 0 || countObjs > 64 {
		return linuxerr.EINVAL
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	userData := u64At(buf[:], 48)
	objs, counts, props, vals, err := readAtomicArrays(t, io, buf[:], countObjs)
	if err != nil {
		return err
	}

	kms := c.dev.kms
	kms.mu.Lock()
	cand := kms.cloneCandidateLocked()
	propOff := 0
	for i, objID := range objs {
		n := int(counts[i])
		for j := range n {
			if err := kms.applyAtomicPropLocked(&cand, objID, props[propOff+j], vals[propOff+j]); err != nil {
				kms.mu.Unlock()
				return err
			}
		}
		propOff += n
	}
	modesetNeeded, err := kms.validateCandidateLocked(&cand, flags&drmModeAtomicAllowModeset != 0)
	if err != nil {
		kms.mu.Unlock()
		return err
	}
	if flags&drmModeAtomicTestOnly != 0 {
		kms.mu.Unlock()
		return nil
	}
	kms.mu.Unlock()

	return c.executeCommit(t, io, &cand, commitOpts{
		nonblock:     flags&drmModeAtomicNonblock != 0,
		wantEvent:    flags&drmModePageFlipEvent != 0,
		allowModeset: modesetNeeded || flags&drmModeAtomicAllowModeset != 0,
		userData:     userData,
	})
}

func readAtomicArrays(t *kernel.Task, io usermem.IO, buf []byte, countObjs uint32) (objs, counts, props []uint32, vals []uint64, err error) {
	if countObjs == 0 {
		return nil, nil, nil, nil, nil
	}
	objs, err = readU32Array(t, io, hostarch.Addr(u64At(buf, 8)), countObjs)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	counts, err = readU32Array(t, io, hostarch.Addr(u64At(buf, 16)), countObjs)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	total := uint64(0)
	for _, n := range counts {
		total += uint64(n)
		if total > 512 {
			return nil, nil, nil, nil, linuxerr.EINVAL
		}
	}
	if total == 0 {
		return objs, counts, nil, nil, nil
	}
	props, err = readU32Array(t, io, hostarch.Addr(u64At(buf, 24)), uint32(total))
	if err != nil {
		return nil, nil, nil, nil, err
	}
	vals, err = readU64Array(t, io, hostarch.Addr(u64At(buf, 32)), uint32(total))
	if err != nil {
		return nil, nil, nil, nil, err
	}
	return objs, counts, props, vals, nil
}

func (s *kmsState) applyAtomicPropLocked(cand *atomicCandidate, objID, propID uint32, val uint64) error {
	switch objID {
	case kmsConnectorID:
		switch propID {
		case propConnCrtcID:
			if val != 0 && val != kmsCrtcID {
				return linuxerr.EINVAL
			}
			cand.connCrtcID = uint32(val)
		case propConnDPMS:
			if val > 3 {
				return linuxerr.EINVAL
			}
			cand.dpms = val
		case propConnLinkStatus:
			if val > 1 {
				return linuxerr.EINVAL
			}
			cand.linkStatus = val
			cand.linkStatusExplicit = true
		default:
			return linuxerr.EINVAL
		}
		return nil
	case kmsCrtcID:
		switch propID {
		case propCrtcActive:
			if val > 1 {
				return linuxerr.EINVAL
			}
			cand.crtcActive = val == 1
		case propCrtcModeID:
			if val == 0 {
				cand.crtcModeID = 0
				cand.crtcHasMode = false
				clear(cand.crtcMode[:])
				return nil
			}
			blob, ok := s.blobs[uint32(val)]
			if !ok || len(blob.data) != sizeDrmModeInfo {
				return linuxerr.EINVAL
			}
			cand.crtcModeID = uint32(val)
			copy(cand.crtcMode[:], blob.data)
			cand.crtcHasMode = true
		case propCrtcOutFencePtr:
			cand.outFencePtr = hostarch.Addr(val)
		default:
			return linuxerr.EINVAL
		}
		return nil
	default:
		idx, ok := planeIndexByID(objID)
		if !ok {
			return linuxerr.ENOENT
		}
		return s.applyPlanePropLocked(cand, idx, propID, val)
	}
}

func (s *kmsState) applyPlanePropLocked(cand *atomicCandidate, idx int, propID uint32, val uint64) error {
	p := &cand.planes[idx]
	switch propID {
	case propPlaneFbID:
		p.fbID = uint32(val)
	case propPlaneCrtcID:
		if val != 0 && val != kmsCrtcID {
			return linuxerr.EINVAL
		}
		p.crtcID = uint32(val)
	case propPlaneSrcX:
		p.srcX = uint32(val)
	case propPlaneSrcY:
		p.srcY = uint32(val)
	case propPlaneSrcW:
		p.srcW = uint32(val)
	case propPlaneSrcH:
		p.srcH = uint32(val)
	case propPlaneCrtcX:
		p.crtcX = int32(val)
	case propPlaneCrtcY:
		p.crtcY = int32(val)
	case propPlaneCrtcW:
		p.crtcW = uint32(val)
	case propPlaneCrtcH:
		p.crtcH = uint32(val)
	case propPlaneInFenceFD:
		cand.inFenceFDs[idx] = int32(val)
	case propPlaneFbDamageClips:
		if val != 0 {
			blob, ok := s.blobs[uint32(val)]
			if !ok || len(blob.data)%sizeDrmModeRect != 0 {
				return linuxerr.EINVAL
			}
		}
		p.damageBlobID = uint32(val)
	case propPlaneHotspotX:
		if p.planeType != drmPlaneTypeCursor {
			return linuxerr.EINVAL
		}
		p.hotspotX = int32(val)
	case propPlaneHotspotY:
		if p.planeType != drmPlaneTypeCursor {
			return linuxerr.EINVAL
		}
		p.hotspotY = int32(val)
	case propPlaneAlpha:
		if p.planeType == drmPlaneTypePrimary || val > 0xffff {
			return linuxerr.EINVAL
		}
		p.alpha = uint32(val)
	case propPlanePixelBlendMode:
		if p.planeType == drmPlaneTypePrimary || val > 2 {
			return linuxerr.EINVAL
		}
		p.blendMode = uint32(val)
	default:
		return linuxerr.EINVAL
	}
	return nil
}

func (s *kmsState) validateCandidateLocked(cand *atomicCandidate, allowModeset bool) (bool, error) {
	modeset := cand.crtcActive != s.crtcActive ||
		cand.crtcModeID != s.crtcModeID ||
		cand.connCrtcID != s.connCrtcID
	if modeset && !allowModeset {
		return false, linuxerr.EINVAL
	}
	if cand.crtcActive {
		if !cand.crtcHasMode || cand.connCrtcID != kmsCrtcID {
			return false, linuxerr.EINVAL
		}
	}
	for i := range kmsNumPlanes {
		p := &cand.planes[i]
		if (p.fbID != 0) != (p.crtcID != 0) {
			return false, linuxerr.EINVAL
		}
		if p.fbID == 0 {
			continue
		}
		fb, ok := s.fbs[p.fbID]
		if !ok {
			return false, linuxerr.ENOENT
		}
		if !slices.Contains(p.formats, fb.fourcc) {
			return false, linuxerr.EINVAL
		}
		if p.srcW == 0 || p.srcH == 0 || p.crtcW == 0 || p.crtcH == 0 {
			return false, linuxerr.EINVAL
		}
	}
	return modeset, nil
}

type commitOpts struct {
	nonblock     bool
	wantEvent    bool
	allowModeset bool
	userData     uint64
}

func (c *drmFD) executeCommit(t *kernel.Task, io usermem.IO, cand *atomicCandidate, opts commitOpts) error {
	kms := c.dev.kms

	// Wait for any previous flip if blocking, or fail with EBUSY if non-blocking.
	for {
		kms.mu.Lock()
		if kms.pendingFlip == nil {
			break
		}
		if opts.nonblock {
			kms.mu.Unlock()
			return linuxerr.EBUSY
		}
		ch := kms.flipDoneCond
		if ch == nil {
			ch = make(chan struct{})
			kms.flipDoneCond = ch
		}
		kms.mu.Unlock()
		if err := t.Block(ch); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}

	// Re-validate under the commit lock to prevent TOCTOU races with concurrent RMFB or modesets.
	if _, err := kms.validateCandidateLocked(cand, opts.allowModeset); err != nil {
		kms.mu.Unlock()
		return err
	}

	// Build wire planes and export per-plane acquire fence FDs outside host RPC.
	wirePlanes, fenceFDs, fenceCleanups, err := kms.buildWireCommitLocked(t, cand)
	if err != nil {
		kms.mu.Unlock()
		return err
	}

	// Synchronously create OUT_FENCE_PTR sync_file FD before ioctl returns.
	var outFence *hostdev.HostFence
	var outGuestFD int32 = -1
	if cand.outFencePtr != 0 {
		outFence = hostdev.NewCompletableFence()
		desc, err := hostdev.NewSyncFileFD(t, "kms-out", "virtio_gpu", []*hostdev.HostFence{outFence})
		if err != nil {
			outFence.DecRef()
			kms.mu.Unlock()
			runFenceCleanups(fenceCleanups, false)
			return err
		}
		fdNum, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
		desc.DecRef(t)
		if err != nil {
			outFence.DecRef()
			kms.mu.Unlock()
			runFenceCleanups(fenceCleanups, false)
			return err
		}
		var fdBuf [4]byte
		put32(fdBuf[:], 0, uint32(fdNum))
		if _, err := io.CopyOut(t, cand.outFencePtr, fdBuf[:], usermem.IOOpts{}); err != nil {
			if removed := t.FDTable().Remove(t, fdNum); removed != nil {
				removed.DecRef(t)
			}
			outFence.DecRef()
			kms.mu.Unlock()
			runFenceCleanups(fenceCleanups, false)
			return err
		}
		outGuestFD = fdNum
	}

	// Snapshot prior state for rollback if the host atomicCommit RPC fails.
	prevConnCrtcID := kms.connCrtcID
	prevDpms := kms.dpms
	prevLinkStatus := kms.linkStatus
	prevCrtcActive := kms.crtcActive
	prevCrtcModeID := kms.crtcModeID
	prevCrtcMode := kms.crtcMode
	prevCrtcHasMode := kms.crtcHasMode
	prevPlanes := kms.planes

	// Apply state and mark flip in-flight.
	kms.connCrtcID = cand.connCrtcID
	kms.dpms = cand.dpms
	if opts.allowModeset && cand.crtcActive && !cand.linkStatusExplicit {
		cand.linkStatus = 0
	}
	kms.linkStatus = cand.linkStatus
	kms.crtcActive = cand.crtcActive
	kms.crtcModeID = cand.crtcModeID
	kms.crtcMode = cand.crtcMode
	kms.crtcHasMode = cand.crtcHasMode
	kms.planes = cand.planes

	kms.nextCommitID++
	commitID := kms.nextCommitID
	doneCh := make(chan struct{})
	pf := &kmsPendingFlip{
		commitID:  commitID,
		client:    c,
		userData:  opts.userData,
		wantEvent: opts.wantEvent,
		outFence:  outFence,
		done:      doneCh,
	}
	kms.pendingFlip = pf
	host := kms.client
	kms.mu.Unlock()

	var wireFlags uint32
	if opts.allowModeset {
		wireFlags |= kmsCommitFlagAllowModeset
	}
	if opts.wantEvent || outFence != nil || !opts.nonblock {
		wireFlags |= kmsCommitFlagWantFlipEvent
	}

	var rpcErr error
	if host != nil {
		rpcErr = host.atomicCommit(commitID, cand.crtcActive, wireFlags, wirePlanes, fenceFDs)
	}
	runFenceCleanups(fenceCleanups, rpcErr == nil)

	if rpcErr != nil {
		kms.mu.Lock()
		if kms.pendingFlip == pf {
			kms.connCrtcID = prevConnCrtcID
			kms.dpms = prevDpms
			kms.linkStatus = prevLinkStatus
			kms.crtcActive = prevCrtcActive
			kms.crtcModeID = prevCrtcModeID
			kms.crtcMode = prevCrtcMode
			kms.crtcHasMode = prevCrtcHasMode
			kms.planes = prevPlanes
			kms.pendingFlip = nil
			if kms.flipDoneCond != nil {
				close(kms.flipDoneCond)
				kms.flipDoneCond = nil
			}
		}
		kms.mu.Unlock()
		if outGuestFD >= 0 {
			if removed := t.FDTable().Remove(t, outGuestFD); removed != nil {
				removed.DecRef(t)
			}
		}
		if outFence != nil {
			outFence.Complete(-1)
			outFence.DecRef()
		}
		return rpcErr
	}

	kms.mu.Lock()
	retired := kms.pruneClosedFBsLocked()
	kms.mu.Unlock()
	for _, fb := range retired {
		if host != nil {
			_ = host.rmFB(fb.id)
		}
		if fb.obj != nil {
			fb.obj.decRef()
		}
	}

	// Offline fallback (no host KMS server, e.g. Sentry unit tests).
	if host == nil {
		kms.onFlipComplete(commitID, 0, 0, -1)
	}

	if !opts.nonblock {
		if err := t.Block(doneCh); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
	return nil
}

func (s *kmsState) buildWireCommitLocked(t *kernel.Task, cand *atomicCandidate) ([]kmsWirePlane, []int, []func(bool), error) {
	planes := make([]kmsWirePlane, kmsNumPlanes)
	var fenceFDs []int
	var cleanups []func(bool)

	for i := range kmsNumPlanes {
		p := &cand.planes[i]
		wp := kmsWirePlane{
			planeIdx:  p.index,
			fbID:      p.fbID,
			srcX:      p.srcX,
			srcY:      p.srcY,
			srcW:      p.srcW,
			srcH:      p.srcH,
			crtcX:     p.crtcX,
			crtcY:     p.crtcY,
			crtcW:     p.crtcW,
			crtcH:     p.crtcH,
			hotspotX:  p.hotspotX,
			hotspotY:  p.hotspotY,
			alpha:     p.alpha,
			blendMode: p.blendMode,
			fenceIdx:  -1,
		}
		if p.damageBlobID != 0 {
			if blob, ok := s.blobs[p.damageBlobID]; ok {
				n := min(len(blob.data)/sizeDrmModeRect, kmsMaxDamage)
				wp.damage = make([]kmsWireRect, n)
				for j := range n {
					off := j * sizeDrmModeRect
					wp.damage[j] = kmsWireRect{
						x1: int32(u32At(blob.data, off+0)),
						y1: int32(u32At(blob.data, off+4)),
						x2: int32(u32At(blob.data, off+8)),
						y2: int32(u32At(blob.data, off+12)),
					}
				}
			}
		}
		if p.fbID != 0 {
			var fences []*hostdev.HostFence
			var decFences bool
			if inFD := cand.inFenceFDs[i]; inFD >= 0 {
				file := t.GetFile(inFD)
				if file == nil {
					runFenceCleanups(cleanups, false)
					return nil, nil, nil, linuxerr.EBADF
				}
				sf, ok := file.Impl().(*hostdev.SyncFileFD)
				if !ok {
					file.DecRef(t)
					runFenceCleanups(cleanups, false)
					return nil, nil, nil, linuxerr.EINVAL
				}
				fences = sf.Fences()
				hostFD, finish, err := hostdev.ExportFencesHostFD(fences, false)
				file.DecRef(t)
				if err != nil {
					runFenceCleanups(cleanups, false)
					return nil, nil, nil, err
				}
				if hostFD >= 0 {
					wp.fenceIdx = int32(len(fenceFDs))
					fenceFDs = append(fenceFDs, hostFD)
					if finish != nil {
						cleanups = append(cleanups, finish)
					}
				}
			} else if fb, ok := s.fbs[p.fbID]; ok && fb.obj != nil {
				fences = fb.obj.snapshotImplicitWriteFences()
				decFences = true
			}
			if decFences && len(fences) > 0 {
				hostFD, finish, err := hostdev.ExportFencesHostFD(fences, false)
				for _, f := range fences {
					f.DecRef()
				}
				if err != nil {
					runFenceCleanups(cleanups, false)
					return nil, nil, nil, err
				}
				if hostFD >= 0 {
					wp.fenceIdx = int32(len(fenceFDs))
					fenceFDs = append(fenceFDs, hostFD)
					if finish != nil {
						cleanups = append(cleanups, finish)
					}
				}
			}
		}
		planes[i] = wp
	}
	return planes, fenceFDs, cleanups, nil
}

func runFenceCleanups(cleanups []func(bool), sent bool) {
	for _, fn := range cleanups {
		fn(sent)
	}
}

func (c *drmFD) commitCurrentState(t *kernel.Task, nonblock, wantEvent bool, userData uint64) error {
	kms := c.dev.kms
	kms.mu.Lock()
	cand := kms.cloneCandidateLocked()
	kms.mu.Unlock()
	return c.executeCommit(t, nil, &cand, commitOpts{
		nonblock:     nonblock,
		wantEvent:    wantEvent,
		allowModeset: true,
		userData:     userData,
	})
}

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
	return c.executeCommit(t, io, &cand, commitOpts{allowModeset: true})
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
