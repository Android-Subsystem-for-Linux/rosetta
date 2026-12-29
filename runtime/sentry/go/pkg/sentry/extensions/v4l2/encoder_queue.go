//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func (e *encoderFD) ioctlReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeRequestBuffers]byte
	count, bufType, memory, err := readReqBufs(ctx, io, addr, buf[:])
	if err != nil {
		return err
	}

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		if memory != v4l2MemoryMmap && memory != v4l2MemoryDmaBuf {
			return linuxerr.EINVAL
		}
		if e.streamingOutput {
			return linuxerr.EBUSY
		}
		e.freeOutputSlotsLocked(ctx)
		e.outMemory = memory
		if count > 0 {
			allocCount := min(max(count, encMinOutputBufs), maxQueueSlots)
			if err := e.allocOutputSlotsLocked(allocCount, memory); err != nil {
				return err
			}
		}
		return writeReqBufs(ctx, io, addr, buf[:], uint32(len(e.outSlots)), v4l2BufCapSupportsMmap|v4l2BufCapSupportsDmaBuf)
	}
	if isCaptureType(bufType) {
		if memory != v4l2MemoryMmap {
			return linuxerr.EINVAL
		}
		if e.streamingCap {
			return linuxerr.EBUSY
		}
		e.freeCaptureSlotsLocked(ctx)
		if count > 0 {
			allocCount := min(max(count, encMinCaptureBufs), maxQueueSlots)
			if err := e.allocCaptureSlotsLocked(allocCount); err != nil {
				return err
			}
		}
		return writeReqBufs(ctx, io, addr, buf[:], uint32(len(e.capSlots)), v4l2BufCapSupportsMmap)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) freeOutputSlotsLocked(ctx context.Context) {
	for _, s := range e.outSlots {
		if s.dmabufFile != nil {
			s.dmabufFile.DecRef(ctx)
			s.dmabufFile = nil
		}
		s.decRefObj(ctx)
	}
	e.outSlots = nil
	e.doneOutput = nil
}

func (e *encoderFD) freeCaptureSlotsLocked(ctx context.Context) {
	for _, s := range e.capSlots {
		s.decRefObj(ctx)
	}
	e.capSlots = nil
	e.doneCapture = nil
}

func (e *encoderFD) allocOutputSlotsLocked(count, memory uint32) error {
	var totalAligned, uvMmapOff uint64
	if e.outFourCC == pixFmtNV12M {
		yAligned, ok := hostdev.HostPageRoundUp(uint64(e.outStrideY) * uint64(e.outHeight))
		if !ok {
			return linuxerr.EINVAL
		}
		uvSize := uint64(e.outStrideUV) * ((uint64(e.outHeight) + 1) / 2)
		var ok2 bool
		totalAligned, ok2 = hostdev.HostPageRoundUp(yAligned + uvSize)
		if !ok2 {
			return linuxerr.EINVAL
		}
		uvMmapOff = yAligned
	} else {
		var ok bool
		totalAligned, ok = hostdev.HostPageRoundUp(uint64(max(e.outSizeImage, calcFrameSize(e.outFourCC, e.outWidth, e.outHeight))))
		if !ok {
			return linuxerr.EINVAL
		}
	}

	memfdName := ""
	if memory == v4l2MemoryMmap {
		memfdName = "asl-video-enc-in"
	}
	base, err := allocQueueSlots(count, outputMmapBase, totalAligned, memfdName, 1)
	if err != nil {
		return err
	}
	slots := make([]*encOutputSlot, len(base))
	for i := range base {
		slots[i] = &encOutputSlot{
			queueSlot:    base[i],
			memory:       memory,
			uvMmapOffset: uvMmapOff,
			dmabufFDNum:  -1,
		}
	}
	e.outSlots = slots
	return nil
}

func (e *encoderFD) allocCaptureSlotsLocked(count uint32) error {
	aligned, ok := hostdev.HostPageRoundUp(uint64(max(e.capSizeImage, defaultOutBufSz)))
	if !ok {
		return linuxerr.EINVAL
	}
	base, err := allocQueueSlots(count, captureMmapBase, aligned, "asl-video-enc-cap", 0x2000)
	if err != nil {
		return err
	}
	slots := make([]*encCaptureSlot, len(base))
	for i := range base {
		slots[i] = &encCaptureSlot{queueSlot: base[i]}
	}
	e.capSlots = slots
	return nil
}

func (e *encoderFD) outputPlanesForSlotLocked(s *encOutputSlot, bufType uint32) []bufferPlaneData {
	memOrFD0 := uint32(s.mmapOffset)
	if s.memory == v4l2MemoryDmaBuf {
		memOrFD0 = uint32(s.dmabufFDNum)
	}
	if isMplaneType(bufType) && e.outFourCC == pixFmtNV12M {
		yLen := e.outStrideY * e.outHeight
		uvLen := e.outStrideUV * ((e.outHeight + 1) / 2)
		memOrFD1 := uint32(s.mmapOffset + s.uvMmapOffset)
		if s.memory == v4l2MemoryDmaBuf {
			memOrFD1 = uint32(s.dmabufFDNum)
		}
		return []bufferPlaneData{
			{bytesUsed: s.bytesUsed, length: yLen, memOrFD: memOrFD0},
			{bytesUsed: s.uvBytesUsed, length: uvLen, memOrFD: memOrFD1, dataOffset: s.uvDataOffset},
		}
	}
	return []bufferPlaneData{{
		bytesUsed: s.bytesUsed,
		length:    uint32(s.length),
		memOrFD:   memOrFD0,
	}}
}

func (e *encoderFD) ioctlQueryBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		if int(idx) >= len(e.outSlots) {
			return linuxerr.EINVAL
		}
		s := e.outSlots[idx]
		return writeBufferOutPlanes(ctx, io, addr, buf[:], bufType, s.memory, s.stateFlags(v4l2BufFlagTimestampCopy), s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(e.capSlots) {
			return linuxerr.EINVAL
		}
		s := e.capSlots[idx]
		return s.writeBuffer(ctx, io, addr, buf[:], bufType, v4l2BufFlagTimestampCopy, 0, s.bytesUsed, s.ptsUs, s.sequence)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) ioctlQBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)
	memory := hostdev.U32At(buf[:], offBufMemory)
	planes, err := readBufferPlanes(t, io, buf[:], bufType)
	if err != nil {
		return err
	}
	ptsUs := hostdev.I64At(buf[:], offBufTimestamp)*1_000_000 + hostdev.I64At(buf[:], offBufTimestamp+8)

	e.mu.Lock()
	defer e.mu.Unlock()
	if e.fatalErr != nil {
		return e.fatalErr
	}
	if isOutputType(bufType) {
		return e.qbufOutputLocked(t, io, addr, buf[:], bufType, memory, idx, planes, ptsUs)
	}
	if isCaptureType(bufType) {
		if memory != v4l2MemoryMmap {
			return linuxerr.EINVAL
		}
		return e.qbufCaptureLocked(t, io, addr, buf[:], bufType, idx)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) qbufOutputLocked(
	t *kernel.Task, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, memory, idx uint32, planes []bufferPlaneData, ptsUs int64,
) error {
	if memory != e.outMemory || int(idx) >= len(e.outSlots) {
		return linuxerr.EINVAL
	}
	s := e.outSlots[idx]
	if s.queued {
		return linuxerr.EINVAL
	}
	var dmabufFile *vfs.FileDescription
	dmabufFDNum := int32(-1)
	if memory == v4l2MemoryDmaBuf {
		dmabufFDNum = int32(planes[0].memOrFD)
		dmabufFile = t.GetFile(dmabufFDNum)
		if dmabufFile == nil {
			return linuxerr.EBADF
		}
	} else {
		if uint64(planes[0].dataOffset)+uint64(planes[0].bytesUsed) > s.length {
			return linuxerr.EINVAL
		}
		if len(planes) > 1 && (s.uvMmapOffset > s.length || uint64(planes[1].dataOffset)+uint64(planes[1].bytesUsed) > s.length-s.uvMmapOffset) {
			return linuxerr.EINVAL
		}
	}

	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = planes[0].bytesUsed
	s.uvBytesUsed = 0
	s.uvDataOffset = 0
	if len(planes) > 1 {
		s.uvBytesUsed = planes[1].bytesUsed
		s.uvDataOffset = planes[1].dataOffset
	}
	s.ptsUs = ptsUs
	s.flags = 0
	if e.pendingForceKF {
		s.flags |= encInputFlagForceKeyframe
		e.pendingForceKF = false
	}
	s.dmabufFDNum = dmabufFDNum
	s.dmabufFile = dmabufFile
	s.gpuBuf = nil
	seq := e.outSeq
	s.sequence = seq
	e.outSeq++

	if e.streamingOutput && e.sessionCreated {
		if err := e.sendEncOutputToHostLocked(t, s); err != nil {
			// sendEncOutputToHostLocked drops e.mu across host RPC; concurrent
			// STREAMOFF/onEncInputDone may already have cleared and DecRef'd
			// s.dmabufFile or re-queued the slot. Only roll back our own state.
			if s.sequence == seq {
				s.queued = false
				s.gpuBuf = nil
			}
			if dmabufFile != nil && s.dmabufFile == dmabufFile {
				s.dmabufFile = nil
				dmabufFile.DecRef(t)
			}
			return err
		}
	}
	return writeBufferOutPlanes(t, io, addr, buf, bufType, s.memory, s.stateFlags(v4l2BufFlagTimestampCopy), s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
}

func (e *encoderFD) qbufCaptureLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, idx uint32,
) error {
	if int(idx) >= len(e.capSlots) {
		return linuxerr.EINVAL
	}
	s := e.capSlots[idx]
	return s.queueCaptureLocked(ctx, io, addr, buf, bufType, v4l2BufFlagTimestampCopy,
		e.streamingCap && e.sessionCreated, func() error { return e.sendEncCaptureToHostLocked(s) })
}

func (e *encoderFD) ioctlDQBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 4)

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		idx, err := e.popDoneOutputLocked(t)
		if err != nil {
			return err
		}
		s := e.outSlots[idx]
		s.done = false
		flags := s.stateFlags(v4l2BufFlagTimestampCopy)
		if s.errStatus != 0 {
			flags |= v4l2BufFlagError
		}
		hostdev.Put32(buf[:], 0, idx)
		return writeBufferOutPlanes(t, io, addr, buf[:], bufType, s.memory, flags, s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
	}
	if isCaptureType(bufType) {
		return e.dqbufCaptureLocked(
			t, io, addr, buf[:], bufType,
			func() int { return len(e.capSlots) },
			func(i int) (*queueSlot, int64, uint32) {
				s := e.capSlots[i]
				return &s.queueSlot, s.ptsUs, s.flags
			},
			func(f uint32) (bool, bool) { return f&encOutputFlagKeyframe != 0, f&encOutputFlagEOS != 0 },
		)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		return streamOnM2MQueueLocked(
			&e.streamingOutput, nil,
			func() int { return len(e.outSlots) },
			e.ensureEncoderLocked,
			func() error {
				for i := 0; !e.streamingOutput && i < len(e.outSlots); i++ {
					if s := e.outSlots[i]; s.memory == v4l2MemoryMmap && !s.registered {
						if err := e.registerOutputSlotLocked(s); err != nil {
							return err
						}
					}
				}
				return nil
			},
			func(i int) error {
				if s := e.outSlots[i]; s.queued && !s.sentHost {
					return e.sendEncOutputToHostLocked(ctx, s)
				}
				return nil
			},
		)
	}
	if isCaptureType(bufType) {
		return streamOnM2MQueueLocked(
			&e.streamingCap, &e.lastBufSent,
			func() int { return len(e.capSlots) },
			e.ensureEncoderLocked,
			func() error {
				for i := 0; !e.streamingCap && i < len(e.capSlots); i++ {
					if s := e.capSlots[i]; !s.registered {
						if err := e.registerCaptureSlotLocked(s); err != nil {
							return err
						}
					}
				}
				return nil
			},
			func(i int) error {
				if s := e.capSlots[i]; s.queued && !s.sentHost {
					return e.sendEncCaptureToHostLocked(s)
				}
				return nil
			},
		)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}

	e.mu.Lock()
	if isOutputType(bufType) {
		var toRelease []*vfs.FileDescription
		for _, s := range e.outSlots {
			if s.dmabufFile != nil {
				toRelease = append(toRelease, s.dmabufFile)
				s.dmabufFile = nil
			}
			s.gpuBuf = nil
			s.resetQueueState()
		}
		client, shouldFlush := e.beginStreamOffLocked(true)
		e.mu.Unlock()
		for _, f := range toRelease {
			f.DecRef(ctx)
		}
		if shouldFlush {
			_ = client.flushEnc()
		}
		e.wq.Notify(waiter.WritableEvents | waiter.ReadableEvents)
		return nil
	}
	if isCaptureType(bufType) {
		for _, s := range e.capSlots {
			s.resetQueueState()
		}
		client, shouldFlush := e.beginStreamOffLocked(false)
		e.mu.Unlock()
		if shouldFlush {
			_ = client.flushEnc()
		}
		e.wq.Notify(waiter.ReadableEvents)
		return nil
	}
	e.mu.Unlock()
	return linuxerr.EINVAL
}
