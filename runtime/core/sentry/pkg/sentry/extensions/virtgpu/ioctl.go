//go:build linux || android

package virtgpu

import (
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (c *drmFD) ioctlGetParam(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuGetParam]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	c.mu.Lock()
	conn, err := c.ensureConnLocked()
	var mask uint64
	if err == nil {
		mask = conn.capsetMask
	}
	c.mu.Unlock()
	if err != nil {
		return err
	}
	var val uint64
	switch u64At(buf[:], 0) {
	case virtgpuParam3DFeatures:
		if mask != 0 {
			val = 1
		}
	case virtgpuParamCapsetQueryFix, virtgpuParamResourceBlob, virtgpuParamHostVisible,
		virtgpuParamCrossDevice, virtgpuParamContextInit, virtgpuParamCreateFencePass:
		val = 1
	case virtgpuParamSupportedCapsets:
		val = mask
	case virtgpuParamExplicitDebugName, virtgpuParamCreateGuestHandle:
		val = 0
	default:
		return linuxerr.EINVAL
	}
	var out [8]byte
	put64(out[:], 0, val)
	_, err = io.CopyOut(ctx, hostarch.Addr(u64At(buf[:], 8)), out[:], usermem.IOOpts{})
	return err
}

func (c *drmFD) ioctlGetCaps(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuGetCaps]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	capID := u32At(buf[:], 0)
	dstAddr := hostarch.Addr(u64At(buf[:], 8))
	dstSize := u32At(buf[:], 16)
	if dstSize == 0 {
		return nil
	}
	c.mu.Lock()
	conn, err := c.ensureConnLocked()
	var caps []byte
	var ok bool
	if err == nil {
		caps, ok = conn.capsets[capID]
	}
	c.mu.Unlock()
	if err != nil {
		return err
	}
	if !ok {
		return linuxerr.EINVAL
	}
	out := make([]byte, dstSize)
	copy(out, caps)
	_, err = io.CopyOut(ctx, dstAddr, out, usermem.IOOpts{})
	return err
}

func (c *drmFD) ioctlContextInit(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuContextInit]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	numParams := u32At(buf[:], 0)
	if numParams > 64 {
		return linuxerr.EINVAL
	}
	capsetID, debugName, err := readContextInitParams(ctx, io, hostarch.Addr(u64At(buf[:], 8)), int(numParams))
	if err != nil {
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.ctxID != 0 {
		if !c.implicitCtx || len(c.handles) > 0 {
			return linuxerr.EEXIST
		}
		if c.conn != nil {
			_ = c.conn.ctxDestroy(c.ctxID)
		}
		c.ctxID = 0
		c.implicitCtx = false
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	ctxID, err := conn.ctxCreate(capsetID, debugName)
	if err != nil {
		return err
	}
	c.ctxID = ctxID
	c.implicitCtx = false
	return nil
}

func readContextInitParams(ctx context.Context, io usermem.IO, addr hostarch.Addr, numParams int) (uint32, string, error) {
	var capsetID uint32
	var debugName string
	if numParams == 0 {
		return 0, "", nil
	}
	raw := make([]byte, numParams*sizeVirtgpuCtxSetParam)
	if _, err := io.CopyIn(ctx, addr, raw, usermem.IOOpts{}); err != nil {
		return 0, "", err
	}
	for i := range numParams {
		off := i * sizeVirtgpuCtxSetParam
		switch u64At(raw, off) {
		case virtgpuCtxParamCapsetID:
			capsetID = uint32(u64At(raw, off+8))
		case virtgpuCtxParamNumRings:
			// Accepted; host Kumquat handles ring_idx per submit.
		case virtgpuCtxParamDebugName:
			if namePtr := u64At(raw, off+8); namePtr != 0 {
				var nameBuf [64]byte
				n, _ := io.CopyIn(ctx, hostarch.Addr(namePtr), nameBuf[:], usermem.IOOpts{})
				for j := range n {
					if nameBuf[j] == 0 {
						n = j
						break
					}
				}
				debugName = string(nameBuf[:n])
			}
		default:
			return 0, "", linuxerr.EINVAL
		}
	}
	return capsetID, debugName, nil
}

func (c *drmFD) ioctlResourceCreate(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuResourceCreate]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	size := u32At(buf[:], 48)
	if size == 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	ctxID, err := c.ensureContextLocked()
	if err != nil {
		return err
	}
	resID, memfd, err := conn.resourceCreate3D(resourceCreate3DArgs{
		target:    u32At(buf[:], 0),
		format:    u32At(buf[:], 4),
		bind:      u32At(buf[:], 8),
		width:     u32At(buf[:], 12),
		height:    u32At(buf[:], 16),
		depth:     u32At(buf[:], 20),
		arraySize: u32At(buf[:], 24),
		lastLevel: u32At(buf[:], 28),
		nrSamples: u32At(buf[:], 32),
		flags:     u32At(buf[:], 36),
		size:      size,
		stride:    u32At(buf[:], 52),
		ctxID:     ctxID,
	})
	if err != nil {
		return err
	}
	obj, err := newGemObject(resID, uint64(size), 0, memfd, false)
	if err != nil {
		_ = conn.ctxDetachResource(ctxID, resID)
		return err
	}
	boHandle := c.allocHandleLocked(obj, true, ctxID)
	put32(buf[:], 40, boHandle)
	put32(buf[:], 44, resID)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlResourceCreateBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuResourceCreateBlob]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobMem := u32At(buf[:], 0)
	blobFlags := u32At(buf[:], 4)
	size := u64At(buf[:], 16)
	cmdSize := u32At(buf[:], 28)
	cmdPtr := hostarch.Addr(u64At(buf[:], 32))
	blobID := u64At(buf[:], 40)
	if blobMem == 0 || size == 0 {
		return linuxerr.EINVAL
	}
	if cmdSize > kumquatMaxCommandSize {
		return linuxerr.EINVAL
	}
	var cmd []byte
	if cmdSize > 0 {
		if cmdPtr == 0 {
			return linuxerr.EFAULT
		}
		cmd = make([]byte, cmdSize)
		if _, err := io.CopyIn(ctx, cmdPtr, cmd, usermem.IOOpts{}); err != nil {
			return err
		}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	ctxID, err := c.ensureContextLocked()
	if err != nil {
		return err
	}
	if len(cmd) > 0 {
		if _, err := conn.submit3D(ctxID, 0, 0, cmd); err != nil {
			return err
		}
	}
	resID, hostFD, handleType, err := conn.resourceCreateBlob(resourceCreateBlobArgs{
		ctxID:     ctxID,
		blobMem:   blobMem,
		blobFlags: blobFlags,
		blobID:    blobID,
		size:      size,
	})
	if err != nil {
		return err
	}
	isDmaBuf := handleType == kumquatHandleTypeMemDmaBuf
	obj, err := newGemObject(resID, size, blobMem, hostFD, isDmaBuf)
	if err != nil {
		_ = conn.ctxDetachResource(ctxID, resID)
		return err
	}
	boHandle := c.allocHandleLocked(obj, true, ctxID)
	put32(buf[:], 8, boHandle)
	put32(buf[:], 12, resID)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlResourceInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuResourceInfo]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	put32(buf[:], 4, entry.obj.resHandle)
	put32(buf[:], 8, uint32(entry.obj.size))
	put32(buf[:], 12, entry.obj.blobMem)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlMap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuMap]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 8)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	put64(buf[:], 0, entry.mmapOffset)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlTransfer(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int, cmdType uint32) error {
	var buf [sizeVirtgpuTransfer]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	c.mu.Lock()
	defer c.mu.Unlock()
	entry, ok := c.handles[boHandle]
	if !ok {
		return linuxerr.ENOENT
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		return err
	}
	fence, err := hostdev.NewHostFence(efd)
	if err != nil {
		return err
	}
	defer fence.DecRef()

	args := transfer3DArgs{
		x:           u32At(buf[:], 4),
		y:           u32At(buf[:], 8),
		z:           u32At(buf[:], 12),
		w:           u32At(buf[:], 16),
		h:           u32At(buf[:], 20),
		d:           u32At(buf[:], 24),
		level:       u32At(buf[:], 28),
		offset:      uint64(u32At(buf[:], 32)),
		stride:      u32At(buf[:], 36),
		layerStride: u32At(buf[:], 40),
		ctxID:       c.ctxID,
		resID:       entry.obj.resHandle,
	}
	if err := conn.transfer3D(cmdType, args, efd); err != nil {
		return err
	}
	entry.obj.addAttachedFence(fence)
	return nil
}

func (c *drmFD) ioctlWait(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuWait]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	flags := u32At(buf[:], 4)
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
	return entry.obj.waitAttached(t, flags&virtgpuWaitNoWait != 0)
}

func waitExecInFence(t *kernel.Task, fdNum int32) error {
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EBADF
	}
	sf, ok := file.Impl().(*hostdev.SyncFileFD)
	if !ok {
		file.DecRef(t)
		return linuxerr.EINVAL
	}
	err := sf.WaitTask(t)
	file.DecRef(t)
	return err
}

func readExecInputs(t *kernel.Task, io usermem.IO, cmdPtr hostarch.Addr, cmdSize uint32, boPtr hostarch.Addr, numBOs uint32) ([]byte, []uint32, error) {
	var cmd []byte
	if cmdSize > 0 {
		cmd = make([]byte, cmdSize)
		if _, err := io.CopyIn(t, cmdPtr, cmd, usermem.IOOpts{}); err != nil {
			return nil, nil, err
		}
	}
	var boHandles []uint32
	if numBOs > 0 {
		rawBOs := make([]byte, int(numBOs)*4)
		if _, err := io.CopyIn(t, boPtr, rawBOs, usermem.IOOpts{}); err != nil {
			return nil, nil, err
		}
		boHandles = make([]uint32, numBOs)
		for i := range int(numBOs) {
			boHandles[i] = u32At(rawBOs, i*4)
		}
	}
	return cmd, boHandles, nil
}

type execSyncobjSpec struct {
	sobj  *drmSyncobj
	flags uint32
	point uint64
}

func (c *drmFD) readExecSyncobjs(t *kernel.Task, io usermem.IO, ptr hostarch.Addr, count, stride uint32, allowReset bool) ([]execSyncobjSpec, error) {
	if count == 0 {
		return nil, nil
	}
	if count > 64 || stride < sizeVirtgpuExecbufSyncobj || stride > 256 {
		return nil, linuxerr.EINVAL
	}
	raw := make([]byte, int(count)*int(stride))
	if _, err := io.CopyIn(t, ptr, raw, usermem.IOOpts{}); err != nil {
		return nil, err
	}
	validFlags := uint32(0)
	if allowReset {
		validFlags = virtgpuExecbufSyncobjReset
	}
	handles := make([]uint32, count)
	flagsArr := make([]uint32, count)
	points := make([]uint64, count)
	for i := range int(count) {
		off := i * int(stride)
		handles[i] = u32At(raw, off)
		flagsArr[i] = u32At(raw, off+4)
		points[i] = u64At(raw, off+8)
		if flagsArr[i]&^validFlags != 0 {
			return nil, linuxerr.EINVAL
		}
	}
	c.mu.Lock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err == nil {
		for _, s := range sobjs {
			s.incRef()
		}
	}
	c.mu.Unlock()
	if err != nil {
		return nil, err
	}
	specs := make([]execSyncobjSpec, count)
	for i := range int(count) {
		specs[i] = execSyncobjSpec{sobj: sobjs[i], flags: flagsArr[i], point: points[i]}
	}
	return specs, nil
}

func releaseExecSyncobjs(specs []execSyncobjSpec) {
	for _, s := range specs {
		s.sobj.decRef(nil)
	}
}

func waitExecInSyncobjs(t *kernel.Task, inSyncs []execSyncobjSpec) error {
	if len(inSyncs) == 0 {
		return nil
	}
	waitSobjs := make([]*drmSyncobj, len(inSyncs))
	waitPts := make([]uint64, len(inSyncs))
	for i, s := range inSyncs {
		waitSobjs[i] = s.sobj
		waitPts[i] = s.point
	}
	_, err := waitSyncobjSlice(t, waitSobjs, waitPts, drmSyncobjWaitFlagsWaitAll|drmSyncobjWaitFlagsWaitForSubmit, math.MaxInt64)
	return err
}

func (c *drmFD) resetExecInSyncobjs(inSyncs []execSyncobjSpec) {
	if len(inSyncs) == 0 {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	conn, err := c.ensureConnLocked()
	if err != nil {
		return
	}
	for _, s := range inSyncs {
		if s.flags&virtgpuExecbufSyncobjReset != 0 && s.point == 0 {
			_ = s.sobj.resetLockedConn(conn)
		}
	}
}

func (c *drmFD) signalExecOutSyncobjs(outSyncs []execSyncobjSpec, fence *hostdev.HostFence) error {
	if len(outSyncs) == 0 {
		return nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	fences := []*hostdev.HostFence{fence}
	for _, s := range outSyncs {
		if err := s.sobj.setPointLockedConn(conn, s.point, fences); err != nil {
			return err
		}
	}
	return nil
}

func (c *drmFD) ioctlExecbuffer(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuExecbuffer]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	flags := u32At(buf[:], 0)
	cmdSize := u32At(buf[:], 4)
	numBOs := u32At(buf[:], 24)
	ringIdx := u32At(buf[:], 32)
	syncStride := u32At(buf[:], 36)
	if 32+uint64(cmdSize) > kumquatMaxCommandSize || numBOs > 1024 || ringIdx > 255 {
		return linuxerr.EINVAL
	}
	inSyncs, err := c.readExecSyncobjs(t, io, hostarch.Addr(u64At(buf[:], 48)), u32At(buf[:], 40), syncStride, true)
	if err != nil {
		return err
	}
	defer releaseExecSyncobjs(inSyncs)
	outSyncs, err := c.readExecSyncobjs(t, io, hostarch.Addr(u64At(buf[:], 56)), u32At(buf[:], 44), syncStride, false)
	if err != nil {
		return err
	}
	defer releaseExecSyncobjs(outSyncs)

	if flags&virtgpuExecbufFenceFDIn != 0 {
		if err := waitExecInFence(t, int32(u32At(buf[:], 28))); err != nil {
			return err
		}
	}
	if err := waitExecInSyncobjs(t, inSyncs); err != nil {
		return err
	}
	cmd, boHandles, err := readExecInputs(t, io, hostarch.Addr(u64At(buf[:], 8)), cmdSize, hostarch.Addr(u64At(buf[:], 16)), numBOs)
	if err != nil {
		return err
	}
	needFence := len(boHandles) > 0 || flags&virtgpuExecbufFenceFDOut != 0 || len(outSyncs) > 0
	objs, hostFenceFD, err := c.submitExec(boHandles, uint8(ringIdx), execHostFlags(flags, needFence), cmd)
	if err != nil {
		return err
	}
	defer func() {
		for _, obj := range objs {
			obj.decRef()
		}
	}()
	c.resetExecInSyncobjs(inSyncs)
	if !needFence {
		return nil
	}
	fence, err := hostdev.NewHostFence(hostFenceFD)
	if err != nil {
		return err
	}
	defer fence.DecRef()
	for _, obj := range objs {
		obj.addAttachedFence(fence)
	}
	if err := c.signalExecOutSyncobjs(outSyncs, fence); err != nil {
		return err
	}
	if flags&virtgpuExecbufFenceFDOut == 0 {
		return nil
	}
	return installExecOutFenceFD(t, io, addr, usize, buf[:], fence)
}

func installExecOutFenceFD(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, buf []byte, fence *hostdev.HostFence) error {
	desc, err := hostdev.NewSyncFileFD(t, "virtio_gpu", "virtio_gpu", []*hostdev.HostFence{fence})
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	guestFD, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	put32(buf, 28, uint32(guestFD))
	if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
		if removed := t.FDTable().Remove(t, guestFD); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

func execHostFlags(flags uint32, needFence bool) uint32 {
	var hostFlags uint32
	if flags&virtgpuExecbufRingIdx != 0 {
		hostFlags |= kumquatFlagRingIdx
	}
	if flags&virtgpuExecbufShareableOut != 0 && flags&virtgpuExecbufFenceFDOut != 0 {
		hostFlags |= kumquatFlagFence | kumquatFlagFenceShareable
	} else if needFence {
		hostFlags |= kumquatFlagFence
	}
	return hostFlags
}

func (c *drmFD) submitExec(boHandles []uint32, ringIdx uint8, hostFlags uint32, cmd []byte) ([]*gemObject, int, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	objs := make([]*gemObject, 0, len(boHandles))
	for _, h := range boHandles {
		entry, ok := c.handles[h]
		if !ok {
			for _, obj := range objs {
				obj.decRef()
			}
			return nil, -1, linuxerr.ENOENT
		}
		entry.obj.incRef()
		objs = append(objs, entry.obj)
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		for _, obj := range objs {
			obj.decRef()
		}
		return nil, -1, err
	}
	hostFenceFD, err := conn.submit3D(c.ctxID, ringIdx, hostFlags, cmd)
	if err != nil {
		for _, obj := range objs {
			obj.decRef()
		}
		return nil, -1, err
	}
	return objs, hostFenceFD, nil
}
