//go:build linux || android

package virtgpu

import (
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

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
		if err := s.sobj.setPointLockedConn(conn, s.point, fences, c.dev.done); err != nil {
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
	if flags&virtgpuExecbufShareableOut != 0 && needFence {
		hostFlags |= kumquatFlagFence | kumquatFlagFenceShareable
	} else if needFence {
		hostFlags |= kumquatFlagFence
	}
	return hostFlags
}

func (c *drmFD) submitExec(boHandles []uint32, ringIdx uint8, hostFlags uint32, cmd []byte) ([]*gemObject, int, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.ctxID == 0 {
		return nil, -1, linuxerr.EINVAL
	}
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
	if len(cmd) >= 8 && u32At(cmd, 0) == gfxstreamContextCreate && len(objs) == 1 {
		wakeFD, wakeErr := conn.asgAttachWake(c.ctxID, objs[0].resHandle)
		if wakeErr == nil {
			wakeErr = objs[0].attachAsgWake(wakeFD)
		}
		if wakeErr != nil {
			if hostFenceFD >= 0 {
				closeFDs([]int{hostFenceFD})
			}
			for _, obj := range objs {
				obj.decRef()
			}
			return nil, -1, wakeErr
		}
	}
	return objs, hostFenceFD, nil
}
