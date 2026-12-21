//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (c *drmFD) ioctlGetParam(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuGetParam]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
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
	switch hostdev.U64At(buf[:], 0) {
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
	hostdev.Put64(out[:], 0, val)
	_, err = io.CopyOut(ctx, hostarch.Addr(hostdev.U64At(buf[:], 8)), out[:], usermem.IOOpts{})
	return err
}

func (c *drmFD) ioctlGetCaps(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuGetCaps]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	capID := hostdev.U32At(buf[:], 0)
	dstAddr := hostarch.Addr(hostdev.U64At(buf[:], 8))
	dstSize := hostdev.U32At(buf[:], 16)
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
	n := min(uint64(dstSize), uint64(len(caps)))
	if n == 0 {
		return nil
	}
	_, err = io.CopyOut(ctx, dstAddr, caps[:n], usermem.IOOpts{})
	return err
}

func (c *drmFD) ioctlContextInit(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuContextInit]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	numParams := hostdev.U32At(buf[:], 0)
	if numParams > 64 {
		return linuxerr.EINVAL
	}
	capsetID, debugName, err := readContextInitParams(ctx, io, hostarch.Addr(hostdev.U64At(buf[:], 8)), int(numParams))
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
		switch hostdev.U64At(raw, off) {
		case virtgpuCtxParamCapsetID:
			capsetID = uint32(hostdev.U64At(raw, off+8))
		case virtgpuCtxParamNumRings:
			// Accepted; host Kumquat handles ring_idx per submit.
		case virtgpuCtxParamDebugName:
			if namePtr := hostdev.U64At(raw, off+8); namePtr != 0 {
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
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	size := hostdev.U32At(buf[:], 48)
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
		target:    hostdev.U32At(buf[:], 0),
		format:    hostdev.U32At(buf[:], 4),
		bind:      hostdev.U32At(buf[:], 8),
		width:     hostdev.U32At(buf[:], 12),
		height:    hostdev.U32At(buf[:], 16),
		depth:     hostdev.U32At(buf[:], 20),
		arraySize: hostdev.U32At(buf[:], 24),
		lastLevel: hostdev.U32At(buf[:], 28),
		nrSamples: hostdev.U32At(buf[:], 32),
		flags:     hostdev.U32At(buf[:], 36),
		size:      size,
		stride:    hostdev.U32At(buf[:], 52),
		ctxID:     ctxID,
	})
	if err != nil {
		return err
	}
	return c.finishResourceCreateLocked(ctx, io, addr, buf[:], usize, conn, ctxID, resID, uint64(size), 0, memfd, false, 40, 44)
}

func (c *drmFD) finishResourceCreateLocked(
	ctx context.Context,
	io usermem.IO,
	addr hostarch.Addr,
	buf []byte,
	usize int,
	conn *kumquatConn,
	ctxID, resID uint32,
	size uint64,
	blobMem uint32,
	hostFD int,
	isDmaBuf bool,
	handleOff, resOff int,
) error {
	obj, err := newGemObject(resID, size, blobMem, hostFD, isDmaBuf)
	if err != nil {
		_ = conn.ctxDetachResource(ctxID, resID)
		return err
	}
	boHandle := c.allocHandleLocked(obj, true, ctxID)
	hostdev.Put32(buf, handleOff, boHandle)
	hostdev.Put32(buf, resOff, resID)
	if err := hostdev.CopyOutStruct(ctx, io, addr, buf, usize); err != nil {
		delete(c.handles, boHandle)
		_ = conn.ctxDetachResource(ctxID, resID)
		obj.decRef()
		return err
	}
	return nil
}

func (c *drmFD) ioctlResourceCreateBlob(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuResourceCreateBlob]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	blobMem := hostdev.U32At(buf[:], 0)
	blobFlags := hostdev.U32At(buf[:], 4)
	size := hostdev.U64At(buf[:], 16)
	cmdSize := hostdev.U32At(buf[:], 28)
	cmdPtr := hostarch.Addr(hostdev.U64At(buf[:], 32))
	blobID := hostdev.U64At(buf[:], 40)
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
	return c.finishResourceCreateLocked(
		ctx,
		io,
		addr,
		buf[:],
		usize,
		conn,
		ctxID,
		resID,
		size,
		blobMem,
		hostFD,
		handleType == kumquatHandleTypeMemDmaBuf,
		8,
		12,
	)
}

func (c *drmFD) ioctlResourceInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuResourceInfo]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	hostdev.Put32(buf[:], 4, entry.obj.resHandle)
	hostdev.Put32(buf[:], 8, uint32(entry.obj.size))
	hostdev.Put32(buf[:], 12, entry.obj.blobMem)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlMap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeVirtgpuMap]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 8)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	hostdev.Put64(buf[:], 0, entry.mmapOffset)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlTransfer(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int, cmdType uint32) error {
	var buf [sizeVirtgpuTransfer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 0)
	c.mu.Lock()
	defer c.mu.Unlock()
	entry, ok := c.handles[boHandle]
	if !ok {
		return linuxerr.ENOENT
	}
	if entry.obj.kind != gemKindVirtgpu || !entry.attached || entry.attachedCtx == 0 {
		return linuxerr.EINVAL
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
		x:           hostdev.U32At(buf[:], 4),
		y:           hostdev.U32At(buf[:], 8),
		z:           hostdev.U32At(buf[:], 12),
		w:           hostdev.U32At(buf[:], 16),
		h:           hostdev.U32At(buf[:], 20),
		d:           hostdev.U32At(buf[:], 24),
		level:       hostdev.U32At(buf[:], 28),
		offset:      uint64(hostdev.U32At(buf[:], 32)),
		stride:      hostdev.U32At(buf[:], 36),
		layerStride: hostdev.U32At(buf[:], 40),
		ctxID:       entry.attachedCtx,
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
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := hostdev.U32At(buf[:], 0)
	flags := hostdev.U32At(buf[:], 4)
	if flags&^(virtgpuWaitNoWait|virtgpuWaitAsgEvent) != 0 {
		return linuxerr.EINVAL
	}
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
	if flags&virtgpuWaitAsgEvent != 0 {
		if flags&virtgpuWaitNoWait != 0 {
			return linuxerr.EINVAL
		}
		return entry.obj.waitAsgWake(t, c.dev.done, &c.dev.doneWQ)
	}
	return entry.obj.waitAttached(t, flags&virtgpuWaitNoWait != 0)
}
