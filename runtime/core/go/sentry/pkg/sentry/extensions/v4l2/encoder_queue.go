//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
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
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	count := min(hostdev.U32At(buf[:], 0), maxQueueSlots)
	bufType := hostdev.U32At(buf[:], 4)
	memory := hostdev.U32At(buf[:], 8)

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
			if err := e.allocOutputSlotsLocked(count, memory); err != nil {
				return err
			}
		}
		hostdev.Put32(buf[:], 0, uint32(len(e.outSlots)))
		hostdev.Put32(buf[:], 12, v4l2BufCapSupportsMmap|v4l2BufCapSupportsDmaBuf)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
			if err := e.allocCaptureSlotsLocked(count); err != nil {
				return err
			}
		}
		hostdev.Put32(buf[:], 0, uint32(len(e.capSlots)))
		hostdev.Put32(buf[:], 12, v4l2BufCapSupportsMmap)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) freeOutputSlotsLocked(ctx context.Context) {
	for _, s := range e.outSlots {
		if s.dmabufFile != nil {
			s.dmabufFile.DecRef(ctx)
			s.dmabufFile = nil
		}
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	e.outSlots = nil
	e.doneOutput = nil
}

func (e *encoderFD) freeCaptureSlotsLocked(ctx context.Context) {
	for _, s := range e.capSlots {
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	e.capSlots = nil
	e.doneCapture = nil
}

func (e *encoderFD) allocOutputSlotsLocked(count, memory uint32) error {
	var totalAligned, uvMmapOff uint64
	if e.outFourCC == pixFmtNV12M {
		yAligned, ok := hostdev.PageRoundUp(uint64(e.outStrideY) * uint64(e.outHeight))
		if !ok {
			return linuxerr.EINVAL
		}
		uvSize := uint64(e.outStrideUV) * ((uint64(e.outHeight) + 1) / 2)
		var ok2 bool
		totalAligned, ok2 = hostdev.PageRoundUp(yAligned + uvSize)
		if !ok2 {
			return linuxerr.EINVAL
		}
		uvMmapOff = yAligned
	} else {
		var ok bool
		totalAligned, ok = hostdev.PageRoundUp(uint64(max(e.outSizeImage, calcFrameSize(e.outFourCC, e.outWidth, e.outHeight))))
		if !ok {
			return linuxerr.EINVAL
		}
	}

	slots := make([]*encOutputSlot, 0, count)
	offset := outputMmapBase
	for i := range count {
		var obj *mmapObject
		if memory == v4l2MemoryMmap {
			var err error
			obj, err = allocMemfdMmapObject("asl-video-enc-in", uint64(i+1), totalAligned)
			if err != nil {
				for _, s := range slots {
					if s.obj != nil {
						s.obj.DecRef(context.Background())
					}
				}
				return err
			}
		}
		slots = append(slots, &encOutputSlot{
			index:        i,
			memory:       memory,
			mmapOffset:   offset,
			uvMmapOffset: uvMmapOff,
			length:       totalAligned,
			obj:          obj,
			dmabufFDNum:  -1,
		})
		offset += totalAligned
	}
	e.outSlots = slots
	return nil
}

func (e *encoderFD) allocCaptureSlotsLocked(count uint32) error {
	aligned, ok := hostdev.PageRoundUp(uint64(max(e.capSizeImage, defaultOutBufSz)))
	if !ok {
		return linuxerr.EINVAL
	}
	slots := make([]*encCaptureSlot, 0, count)
	offset := captureMmapBase
	for i := range count {
		obj, err := allocMemfdMmapObject("asl-video-enc-cap", uint64(0x2000+i), aligned)
		if err != nil {
			for _, s := range slots {
				s.obj.DecRef(context.Background())
			}
			return err
		}
		slots = append(slots, &encCaptureSlot{
			index:      i,
			mmapOffset: offset,
			length:     aligned,
			obj:        obj,
		})
		offset += aligned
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
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
		return writeBufferOutPlanes(ctx, io, addr, buf[:], bufType, s.memory, flags, s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(e.capSlots) {
			return linuxerr.EINVAL
		}
		s := e.capSlots[idx]
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
		return writeBufferOut(ctx, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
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

	if e.streamingOutput && e.encoderCreated {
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
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
	return writeBufferOutPlanes(t, io, addr, buf, bufType, s.memory, flags, s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
}

func (e *encoderFD) qbufCaptureLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, idx uint32,
) error {
	if int(idx) >= len(e.capSlots) {
		return linuxerr.EINVAL
	}
	s := e.capSlots[idx]
	if s.queued {
		return linuxerr.EINVAL
	}
	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = 0
	if e.streamingCap && e.encoderCreated {
		if err := e.sendEncCaptureToHostLocked(s); err != nil {
			s.queued = false
			return err
		}
	}
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
	return writeBufferOut(ctx, io, addr, buf, bufType, 0, uint32(s.length), uint32(s.mmapOffset), flags, 0, s.sequence)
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
		if !e.streamingOutput {
			return linuxerr.EINVAL
		}
		err := waitForQueueReady(t, &e.mu, &e.wq, e.nonBlocking(), func() bool {
			return !e.streamingOutput || len(e.doneOutput) > 0 || e.fatalErr != nil
		})
		if err != nil {
			return err
		}
		if e.fatalErr != nil {
			return e.fatalErr
		}
		if !e.streamingOutput {
			return linuxerr.EINVAL
		}
		idx := e.doneOutput[0]
		e.doneOutput = e.doneOutput[1:]
		s := e.outSlots[idx]
		s.done = false
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false)
		if s.errStatus != 0 {
			flags |= v4l2BufFlagError
		}
		hostdev.Put32(buf[:], 0, idx)
		return writeBufferOutPlanes(t, io, addr, buf[:], bufType, s.memory, flags, s.ptsUs, s.sequence, e.outputPlanesForSlotLocked(s, bufType))
	}
	if isCaptureType(bufType) {
		return e.dqbufCaptureLocked(t, io, addr, buf[:], bufType)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) dqbufCaptureLocked(t *kernel.Task, io usermem.IO, addr hostarch.Addr, buf []byte, bufType uint32) error {
	if !e.streamingCap {
		return linuxerr.EINVAL
	}
	err := waitForQueueReady(t, &e.mu, &e.wq, e.nonBlocking(), func() bool {
		return !e.streamingCap || len(e.doneCapture) > 0 || e.eosReached || e.fatalErr != nil
	})
	if err != nil {
		return err
	}
	if e.fatalErr != nil {
		return e.fatalErr
	}
	if !e.streamingCap {
		return linuxerr.EINVAL
	}
	if len(e.doneCapture) == 0 && e.eosReached {
		if e.lastBufSent {
			return linuxerr.EPIPE
		}
		for _, s := range e.capSlots {
			if s.queued {
				s.queued = false
				s.sentHost = false
				e.lastBufSent = true
				flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false) | v4l2BufFlagLast
				hostdev.Put32(buf, 0, s.index)
				return writeBufferOut(t, io, addr, buf, bufType, 0, uint32(s.length), uint32(s.mmapOffset), flags, 0, e.capSeq)
			}
		}
		e.lastBufSent = true
		return linuxerr.EPIPE
	}
	idx := e.doneCapture[0]
	e.doneCapture = e.doneCapture[1:]
	s := e.capSlots[idx]
	s.done = false
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false)
	if s.flags&encOutputFlagKeyframe != 0 {
		flags |= v4l2BufFlagKeyframe
	}
	if (s.flags&encOutputFlagEOS != 0 || (e.eosReached && len(e.doneCapture) == 0)) && !e.lastBufSent {
		flags |= v4l2BufFlagLast
		e.lastBufSent = true
	}
	hostdev.Put32(buf, 0, idx)
	return writeBufferOut(t, io, addr, buf, bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
}

func (e *encoderFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		return e.streamOnOutputLocked(ctx)
	}
	if isCaptureType(bufType) {
		return e.streamOnCaptureLocked()
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) streamOnOutputLocked(ctx context.Context) error {
	if len(e.outSlots) == 0 {
		return linuxerr.EINVAL
	}
	if e.streamingOutput {
		return nil
	}
	if err := e.ensureEncoderLocked(); err != nil {
		return err
	}
	if len(e.outSlots) == 0 {
		return linuxerr.EINVAL
	}
	if e.streamingOutput {
		return nil
	}
	for i := 0; !e.streamingOutput && i < len(e.outSlots); i++ {
		if s := e.outSlots[i]; s.memory == v4l2MemoryMmap && !s.registered {
			if err := e.registerOutputSlotLocked(s); err != nil {
				return err
			}
		}
	}
	if e.streamingOutput {
		return nil
	}
	if len(e.outSlots) == 0 {
		return linuxerr.EINVAL
	}
	e.streamingOutput = true
	for i := 0; e.streamingOutput && i < len(e.outSlots); i++ {
		if s := e.outSlots[i]; s.queued && !s.sentHost {
			if err := e.sendEncOutputToHostLocked(ctx, s); err != nil {
				e.streamingOutput = false
				return err
			}
		}
	}
	return nil
}

func (e *encoderFD) streamOnCaptureLocked() error {
	if len(e.capSlots) == 0 {
		return linuxerr.EINVAL
	}
	if e.streamingCap {
		return nil
	}
	if err := e.ensureEncoderLocked(); err != nil {
		return err
	}
	if len(e.capSlots) == 0 {
		return linuxerr.EINVAL
	}
	if e.streamingCap {
		return nil
	}
	for i := 0; !e.streamingCap && i < len(e.capSlots); i++ {
		if s := e.capSlots[i]; !s.registered {
			if err := e.registerCaptureSlotLocked(s); err != nil {
				return err
			}
		}
	}
	if e.streamingCap {
		return nil
	}
	if len(e.capSlots) == 0 {
		return linuxerr.EINVAL
	}
	e.streamingCap = true
	e.lastBufSent = false
	for i := 0; e.streamingCap && i < len(e.capSlots); i++ {
		if s := e.capSlots[i]; s.queued && !s.sentHost {
			if err := e.sendEncCaptureToHostLocked(s); err != nil {
				e.streamingCap = false
				return err
			}
		}
	}
	return nil
}

func (e *encoderFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)

	e.mu.Lock()
	if isOutputType(bufType) {
		e.streamingOutput = false
		var toRelease []*vfs.FileDescription
		for _, s := range e.outSlots {
			if s.dmabufFile != nil {
				toRelease = append(toRelease, s.dmabufFile)
				s.dmabufFile = nil
			}
			s.gpuBuf = nil
			s.queued, s.sentHost, s.done = false, false, false
		}
		e.doneOutput = nil
		e.draining, e.eosReached, e.lastBufSent = false, false, false
		shouldFlush := e.encoderCreated && e.client != nil
		client := e.client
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
		e.streamingCap = false
		for _, s := range e.capSlots {
			s.queued, s.sentHost, s.done = false, false, false
		}
		e.doneCapture = nil
		e.eosReached, e.lastBufSent = false, false
		shouldFlush := e.encoderCreated && e.client != nil
		client := e.client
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
