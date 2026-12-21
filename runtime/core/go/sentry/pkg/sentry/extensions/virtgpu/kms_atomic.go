//go:build linux || android

package virtgpu

import (
	"slices"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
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
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	flags := hostdev.U32At(buf[:], 0)
	countObjs := hostdev.U32At(buf[:], 4)
	if flags&^uint32(drmModeAtomicValidFlags) != 0 || flags&drmModePageFlipAsync != 0 {
		return linuxerr.EINVAL
	}
	if hostdev.U64At(buf[:], 40) != 0 || countObjs > 64 {
		return linuxerr.EINVAL
	}
	if err := c.dev.kms.requireMaster(c); err != nil {
		return err
	}
	userData := hostdev.U64At(buf[:], 48)
	objs, counts, props, vals, err := readAtomicArrays(t, io, buf[:], countObjs)
	if err != nil {
		return err
	}

	applyProps := func(kms *kmsState, cand *atomicCandidate) error {
		propOff := 0
		for i, objID := range objs {
			n := int(counts[i])
			for j := range n {
				if err := kms.applyAtomicPropLocked(cand, objID, props[propOff+j], vals[propOff+j]); err != nil {
					return err
				}
			}
			propOff += n
		}
		return nil
	}

	allowModeset := flags&drmModeAtomicAllowModeset != 0
	if flags&drmModeAtomicTestOnly != 0 {
		kms := c.dev.kms
		kms.mu.Lock()
		cand := kms.cloneCandidateLocked()
		err := applyProps(kms, &cand)
		if err == nil {
			_, err = kms.validateCandidateLocked(&cand, allowModeset)
		}
		kms.mu.Unlock()
		return err
	}

	return c.executeCommit(t, io, commitOpts{
		nonblock:     flags&drmModeAtomicNonblock != 0,
		wantEvent:    flags&drmModePageFlipEvent != 0,
		allowModeset: allowModeset,
		userData:     userData,
	}, applyProps)
}

func readAtomicArrays(t *kernel.Task, io usermem.IO, buf []byte, countObjs uint32) (objs, counts, props []uint32, vals []uint64, err error) {
	if countObjs == 0 {
		return nil, nil, nil, nil, nil
	}
	objs, err = readU32Array(t, io, hostarch.Addr(hostdev.U64At(buf, 8)), countObjs)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	counts, err = readU32Array(t, io, hostarch.Addr(hostdev.U64At(buf, 16)), countObjs)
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
	props, err = readU32Array(t, io, hostarch.Addr(hostdev.U64At(buf, 24)), uint32(total))
	if err != nil {
		return nil, nil, nil, nil, err
	}
	vals, err = readU64Array(t, io, hostarch.Addr(hostdev.U64At(buf, 32)), uint32(total))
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

func (c *drmFD) executeCommit(
	t *kernel.Task,
	io usermem.IO,
	opts commitOpts,
	mutate func(*kmsState, *atomicCandidate) error,
) error {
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

	// Clone live state and apply mutations atomically after pendingFlip drains so
	// concurrent commits and display hotplug updates cannot be overwritten.
	cand := kms.cloneCandidateLocked()
	if mutate != nil {
		if err := mutate(kms, &cand); err != nil {
			kms.mu.Unlock()
			return err
		}
	}
	modesetNeeded, err := kms.validateCandidateLocked(&cand, opts.allowModeset)
	if err != nil {
		kms.mu.Unlock()
		return err
	}
	allowModeset := modesetNeeded || opts.allowModeset

	// Build wire planes and export per-plane acquire fence FDs outside host RPC.
	wirePlanes, fenceFDs, fenceCleanups, err := kms.buildWireCommitLocked(t, &cand)
	if err != nil {
		kms.mu.Unlock()
		return err
	}

	// Allocate the out-fence object under kms.mu, but defer guest FD table
	// installation and io.CopyOut until after kms.mu is released so guest memory
	// faults cannot run under kms.mu.
	var outFence *hostdev.HostFence
	if cand.outFencePtr != 0 {
		outFence = hostdev.NewCompletableFence()
	}

	// Snapshot prior state for rollback if guest CopyOut or host atomicCommit fails.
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
	if allowModeset && cand.crtcActive && !cand.linkStatusExplicit {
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

	rollback := func(outGuestFD int32) {
		var releaseOutFence *hostdev.HostFence
		kms.mu.Lock()
		if kms.pendingFlip == pf {
			kms.pendingFlip = nil
			if kms.flipDoneCond != nil {
				close(kms.flipDoneCond)
				kms.flipDoneCond = nil
			}
			releaseOutFence = outFence
		}
		if kms.nextCommitID == commitID {
			kms.connCrtcID = prevConnCrtcID
			kms.dpms = prevDpms
			kms.linkStatus = prevLinkStatus
			kms.crtcActive = prevCrtcActive
			kms.crtcModeID = prevCrtcModeID
			kms.crtcMode = prevCrtcMode
			kms.crtcHasMode = prevCrtcHasMode
			kms.planes = prevPlanes
		}
		kms.mu.Unlock()
		if outGuestFD >= 0 {
			if removed := t.FDTable().Remove(t, outGuestFD); removed != nil {
				removed.DecRef(t)
			}
			var negBuf [4]byte
			hostdev.Put32(negBuf[:], 0, ^uint32(0))
			_, _ = io.CopyOut(t, cand.outFencePtr, negBuf[:], usermem.IOOpts{})
		}
		if releaseOutFence != nil {
			releaseOutFence.Complete(-1)
			releaseOutFence.DecRef()
		}
	}

	var outGuestFD int32 = -1
	if outFence != nil {
		desc, err := hostdev.NewSyncFileFD(t, "kms-out", "virtio_gpu", []*hostdev.HostFence{outFence})
		if err != nil {
			runFenceCleanups(fenceCleanups, false)
			rollback(-1)
			return err
		}
		fdNum, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
		desc.DecRef(t)
		if err != nil {
			runFenceCleanups(fenceCleanups, false)
			rollback(-1)
			return err
		}
		var fdBuf [4]byte
		hostdev.Put32(fdBuf[:], 0, uint32(fdNum))
		if _, err := io.CopyOut(t, cand.outFencePtr, fdBuf[:], usermem.IOOpts{}); err != nil {
			if removed := t.FDTable().Remove(t, fdNum); removed != nil {
				removed.DecRef(t)
			}
			runFenceCleanups(fenceCleanups, false)
			rollback(-1)
			return err
		}
		outGuestFD = fdNum
	}

	var wireFlags uint32
	if allowModeset {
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
		rollback(outGuestFD)
		return rpcErr
	}

	kms.mu.Lock()
	if prevCrtcModeID != 0 && prevCrtcModeID != kms.crtcModeID {
		if oldBlob, ok := kms.blobs[prevCrtcModeID]; ok && !oldBlob.immutable && oldBlob.owner == nil {
			delete(kms.blobs, prevCrtcModeID)
		}
	}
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
			return linuxerr.ConvertIntr(err, linuxerr.EINTR)
		}
	}
	return nil
}

func (s *kmsState) planeAcquireFencesLocked(t *kernel.Task, fbID uint32, inFD int32) ([]*hostdev.HostFence, func(), error) {
	if inFD >= 0 {
		file := t.GetFile(inFD)
		if file == nil {
			return nil, nil, linuxerr.EBADF
		}
		sf, ok := file.Impl().(*hostdev.SyncFileFD)
		if !ok {
			file.DecRef(t)
			return nil, nil, linuxerr.EINVAL
		}
		return sf.Fences(), func() { file.DecRef(t) }, nil
	}
	fb, ok := s.fbs[fbID]
	if !ok || fb.obj == nil {
		return nil, nil, nil
	}
	fences := fb.obj.snapshotImplicitWriteFences()
	if len(fences) == 0 {
		return nil, nil, nil
	}
	return fences, func() {
		for _, f := range fences {
			f.DecRef()
		}
	}, nil
}

func (s *kmsState) buildWireCommitLocked(t *kernel.Task, cand *atomicCandidate) ([]kmsWirePlane, []int, []func(bool), error) {
	planes := make([]kmsWirePlane, kmsNumPlanes)
	var fenceFDs []int
	var cleanups []func(bool)
	remainingDamage := kmsMaxDamage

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
		if p.fbID != 0 && p.damageBlobID != 0 && remainingDamage > 0 {
			if blob, ok := s.blobs[p.damageBlobID]; ok {
				n := min(len(blob.data)/sizeDrmModeRect, remainingDamage)
				remainingDamage -= n
				wp.damage = make([]kmsWireRect, n)
				for j := range n {
					off := j * sizeDrmModeRect
					wp.damage[j] = kmsWireRect{
						x1: int32(hostdev.U32At(blob.data, off+0)),
						y1: int32(hostdev.U32At(blob.data, off+4)),
						x2: int32(hostdev.U32At(blob.data, off+8)),
						y2: int32(hostdev.U32At(blob.data, off+12)),
					}
				}
			}
		}
		if p.fbID != 0 {
			fences, release, err := s.planeAcquireFencesLocked(t, p.fbID, cand.inFenceFDs[i])
			if err != nil {
				runFenceCleanups(cleanups, false)
				return nil, nil, nil, err
			}
			hostFD, finish, err := hostdev.ExportFencesHostFD(fences, false, s.done)
			if release != nil {
				release()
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
		planes[i] = wp
	}
	return planes, fenceFDs, cleanups, nil
}

func runFenceCleanups(cleanups []func(bool), sent bool) {
	for _, fn := range cleanups {
		fn(sent)
	}
}
