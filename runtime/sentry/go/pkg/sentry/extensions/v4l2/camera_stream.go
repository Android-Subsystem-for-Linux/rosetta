//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func (c *cameraFD) ioctlReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeRequestBuffers]byte
	count, bufType, memory, err := readReqBufs(ctx, io, addr, buf[:])
	if err != nil {
		return err
	}
	if bufType != v4l2BufTypeVideoCapture || memory != v4l2MemoryMmap {
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	if c.streaming || c.starting {
		return linuxerr.EBUSY
	}
	c.freeSlotsLocked(ctx)
	if count > 0 {
		aligned, ok := hostdev.HostPageRoundUp(uint64(max(c.sizeImage, calcFrameSize(c.fourcc, c.width, c.height))))
		if !ok {
			return linuxerr.EINVAL
		}
		base, err := allocQueueSlots(count, captureMmapBase, aligned, "", 0)
		if err != nil {
			return err
		}
		slots := make([]*cameraSlot, len(base))
		for i := range base {
			slots[i] = &cameraSlot{
				queueSlot: base[i],
				ref:       newCameraSlotRef(uint32(i), c.dev.socketPath, c.dev.broker, c.width, c.height, c.fourcc, aligned),
				fenceFD:   -1,
			}
		}
		c.slots = slots
	}
	return writeReqBufs(ctx, io, addr, buf[:], uint32(len(c.slots)), v4l2BufCapSupportsMmap)
}

func (c *cameraFD) freeSlotsLocked(ctx context.Context) {
	for _, s := range c.slots {
		s.closePendingFence()
		if s.ref != nil {
			s.ref.detachClient()
			s.ref.decRef(ctx)
		}
		s.decRefObj(ctx)
	}
	c.slots = nil
	c.doneSlots = nil
	c.hasExportedBuf = false
	c.hasCPUMmap = false
}

func (c *cameraFD) ioctlQueryBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	if hostdev.U32At(buf[:], 4) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if int(idx) >= len(c.slots) {
		return linuxerr.EINVAL
	}
	s := c.slots[idx]
	return s.writeBuffer(ctx, io, addr, buf[:], v4l2BufTypeVideoCapture, v4l2BufFlagTimestampMonotonic, 0, s.bytesUsed, s.timestampNs/1000, s.sequence)
}

func (c *cameraFD) ioctlQBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	if hostdev.U32At(buf[:], 4) != v4l2BufTypeVideoCapture || hostdev.U32At(buf[:], offBufMemory) != v4l2MemoryMmap {
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	if c.fatalErr != nil {
		return c.fatalErr
	}
	if int(idx) >= len(c.slots) {
		return linuxerr.EINVAL
	}
	s := c.slots[idx]
	if s.queued {
		return linuxerr.EINVAL
	}
	s.closePendingFence()
	return s.queueCaptureLocked(ctx, io, addr, buf[:], v4l2BufTypeVideoCapture, v4l2BufFlagTimestampMonotonic,
		c.streaming && c.client != nil, func() error { return c.sendSlotToHostLocked(s) })
}

func (c *cameraFD) sendSlotToHostLocked(s *cameraSlot) error {
	if s.sentHost || c.client == nil {
		return nil
	}
	client := c.client
	idx := s.index
	s.sentHost = true
	c.mu.Unlock()
	err := client.queueSlot(idx)
	c.mu.Lock()
	if err != nil {
		s.sentHost = false
	}
	return err
}

func (c *cameraFD) ioctlDQBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 4) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	if err := c.waitStreamReadyLocked(t, &c.streaming, func() bool {
		return len(c.doneSlots) > 0
	}); err != nil {
		return err
	}
	idx := c.doneSlots[0]
	c.doneSlots = c.doneSlots[1:]
	s := c.slots[idx]
	s.done = false

	// Atomically refresh the mutable slot-bound dma-buf metadata on every DQBUF.
	if s.ref != nil {
		fenceFD := s.fenceFD
		s.fenceFD = -1
		s.ref.updateFrame(s.poolID, s.bufID, s.generation, fenceFD, s.width, s.height, c.fourcc, uint64(max(s.bytesUsed, c.sizeImage)))
	}
	hostdev.Put32(buf[:], 0, idx)
	return s.writeBuffer(t, io, addr, buf[:], v4l2BufTypeVideoCapture, v4l2BufFlagTimestampMonotonic, 0, s.bytesUsed, s.timestampNs/1000, s.sequence)
}

func (c *cameraFD) ioctlExpBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeExportBuffer]byte
	bufType, idx, plane, flags, err := readExpBufRequest(t, io, addr, buf[:])
	if err != nil {
		return err
	}
	if bufType != v4l2BufTypeVideoCapture || plane != 0 {
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	if int(idx) >= len(c.slots) || c.slots[idx].ref == nil {
		c.mu.Unlock()
		return linuxerr.EINVAL
	}
	s := c.slots[idx]
	if !c.streaming {
		c.hasExportedBuf = true
	}
	slotRef := s.ref
	slotRef.incRef()
	c.mu.Unlock()
	defer slotRef.decRef(t)

	desc, err := newCameraDmaBufFD(t, expBufOpenFlags(flags), slotRef)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return hostdev.InstallFDAndCopyOut(t, io, addr, buf[:], len(buf), 16, desc, kernel.FDFlags{CloseOnExec: flags&linux.O_CLOEXEC != 0})
}

func (c *cameraFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}
	if bufType != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}

	startReq, slotsSnap, alreadyStreaming, err := c.prepareStreamOnLocked()
	if err != nil || alreadyStreaming {
		return err
	}

	client, err := c.startHostCamera(ctx, startReq, slotsSnap)
	if err != nil {
		c.mu.Lock()
		c.fatalErr = err
		c.finishStartingLocked()
		c.mu.Unlock()
		c.wq.Notify(waiter.ReadableEvents | waiter.EventErr)
		return err
	}
	return c.finishStreamOn(ctx, client, startReq.mode)
}

type camSlotSnapshot struct {
	index  uint32
	length uint64
	obj    *mmapObject
}

func (c *cameraFD) finishStartingLocked() {
	if c.starting {
		c.starting = false
		if c.startDone != nil {
			close(c.startDone)
			c.startDone = nil
		}
	}
}

func (c *cameraFD) prepareStreamOnLocked() (camStartParams, []camSlotSnapshot, bool, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	for c.starting {
		done := c.startDone
		c.mu.Unlock()
		<-done
		c.mu.Lock()
	}
	if c.closed {
		return camStartParams{}, nil, false, linuxerr.EBADF
	}
	if len(c.slots) == 0 {
		return camStartParams{}, nil, false, linuxerr.EINVAL
	}
	if c.streaming {
		return camStartParams{}, nil, true, nil
	}
	mode := camStreamModeCPUMemfd
	if c.hasExportedBuf && !c.hasCPUMmap && c.fourcc == pixFmtNV12 && c.dev.info.SupportsHWZeroCopy {
		mode = camStreamModeHWAhb
	}
	pixfmt, ok := camPixFmtToWire(c.fourcc)
	if !ok {
		return camStartParams{}, nil, false, linuxerr.EINVAL
	}
	if mode == camStreamModeCPUMemfd {
		for _, s := range c.slots {
			if s.obj == nil {
				obj, err := allocMemfdMmapObject("asl-camera-slot", uint64(0x3000+s.index), s.length)
				if err != nil {
					return camStartParams{}, nil, false, err
				}
				s.obj = obj
			}
		}
	}
	req := camStartParams{
		cameraIndex: c.dev.info.CameraIndex,
		mode:        mode,
		pixfmt:      pixfmt,
		width:       c.width,
		height:      c.height,
		fps:         max(c.fps, 1),
		numSlots:    uint32(len(c.slots)),
	}
	c.fatalErr = nil
	c.hasBaseTS = false
	c.lastGuestTSNs = 0
	snap := make([]camSlotSnapshot, len(c.slots))
	for i, s := range c.slots {
		if mode == camStreamModeCPUMemfd && s.obj != nil {
			s.obj.IncRef()
		}
		snap[i] = camSlotSnapshot{
			index:  s.index,
			length: s.length,
			obj:    s.obj,
		}
	}
	c.starting = true
	c.startDone = make(chan struct{})
	return req, snap, false, nil
}

func (c *cameraFD) finishStreamOn(ctx context.Context, client *cameraClient, mode uint32) error {
	c.mu.Lock()
	if c.closed || len(c.slots) == 0 || c.streaming {
		closed := c.closed
		c.finishStartingLocked()
		c.mu.Unlock()
		_ = client.stopStream()
		client.close()
		if closed {
			return linuxerr.EBADF
		}
		return linuxerr.EINVAL
	}
	c.client = client
	c.streamMode = mode
	c.streaming = true
	hwMode := mode == camStreamModeHWAhb
	for _, s := range c.slots {
		if s.ref != nil {
			var cpuObj *mmapObject
			if !hwMode {
				cpuObj = s.obj
			}
			s.ref.bindMode(ctx, client, hwMode, cpuObj, c.width, c.height, c.fourcc, s.length)
		}
	}
	c.finishStartingLocked()
	var sendErr error
	for i := 0; c.streaming && i < len(c.slots); i++ {
		if s := c.slots[i]; s.queued && !s.sentHost {
			if err := c.sendSlotToHostLocked(s); err != nil {
				sendErr = err
				break
			}
		}
	}
	if sendErr != nil {
		if c.client == client {
			c.client = nil
			c.streaming = false
			for _, s := range c.slots {
				if s.ref != nil {
					s.ref.detachClient()
				}
			}
			c.mu.Unlock()
			_ = client.stopStream()
			client.close()
			return sendErr
		}
		c.mu.Unlock()
		return sendErr
	}
	c.mu.Unlock()
	return nil
}

func (c *cameraFD) startHostCamera(ctx context.Context, req camStartParams, slots []camSlotSnapshot) (*cameraClient, error) {
	defer func() {
		if req.mode == camStreamModeCPUMemfd {
			for _, s := range slots {
				if s.obj != nil {
					s.obj.DecRef(ctx)
				}
			}
		}
	}()
	client, err := dialCameraClient(ctx, c.dev.socketPath, c.dev.ensureHost, c.dev.broker, c)
	if err != nil {
		return nil, err
	}
	if err := client.startStream(req); err != nil {
		client.close()
		return nil, err
	}
	if req.mode == camStreamModeCPUMemfd {
		for _, s := range slots {
			if s.obj == nil || s.obj.Backing == nil {
				_ = client.stopStream()
				client.close()
				return nil, linuxerr.EINVAL
			}
			if err := client.registerSlot(s.index, uint32(s.length), s.obj.Backing.FD()); err != nil {
				_ = client.stopStream()
				client.close()
				return nil, err
			}
		}
	}
	return client, nil
}

func (c *cameraFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}
	if bufType != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	client := c.stopStreamInternal(true)
	if client != nil {
		_ = client.stopStream()
		client.close()
	}
	return nil
}
