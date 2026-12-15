//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (v *videoFD) ioctlReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeRequestBuffers]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	count := u32At(buf[:], 0)
	bufType := u32At(buf[:], 4)
	memory := u32At(buf[:], 8)
	if memory != v4l2MemoryMmap {
		return linuxerr.EINVAL
	}
	if count > maxQueueSlots {
		count = maxQueueSlots
	}

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if v.streamingOutput {
			return linuxerr.EBUSY
		}
		v.freeOutputSlotsLocked(ctx)
		if count > 0 {
			if err := v.allocOutputSlotsLocked(count); err != nil {
				return err
			}
		}
		put32(buf[:], 0, uint32(len(v.outSlots)))
		put32(buf[:], 12, v4l2BufCapSupportsMmap)
		return copyOutStruct(ctx, io, addr, buf[:])
	}
	if isCaptureType(bufType) {
		if v.streamingCap {
			return linuxerr.EBUSY
		}
		v.freeCaptureSlotsLocked(ctx)
		if count > 0 {
			if err := v.allocCaptureSlotsLocked(count); err != nil {
				return err
			}
		}
		put32(buf[:], 0, uint32(len(v.capSlots)))
		put32(buf[:], 12, v4l2BufCapSupportsMmap)
		return copyOutStruct(ctx, io, addr, buf[:])
	}
	return linuxerr.EINVAL
}

func (v *videoFD) freeOutputSlotsLocked(ctx context.Context) {
	for _, s := range v.outSlots {
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	v.outSlots = nil
	v.doneOutput = nil
}

func (v *videoFD) freeCaptureSlotsLocked(ctx context.Context) {
	for _, s := range v.capSlots {
		if s.frameHandle != 0 && v.client != nil {
			v.client.releaseCapture(s.index)
		}
		s.closeHostFDs()
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	v.capSlots = nil
	v.doneCapture = nil
	v.captureMapped = false
}

func (v *videoFD) allocOutputSlotsLocked(count uint32) error {
	size := uint64(max(v.outSizeImage, defaultOutBufSz))
	aligned, ok := pageRoundUp(size)
	if !ok {
		return linuxerr.EINVAL
	}
	slots := make([]*outputSlot, 0, count)
	offset := outputMmapBase
	for i := range count {
		backing, err := hostdev.CreateMemfdBacking("asl-video-in", aligned)
		if err != nil {
			freePartialOut(slots)
			return err
		}
		obj, err := newMmapObject(uint64(i+1), aligned, backing)
		if err != nil {
			_ = backing.Close()
			freePartialOut(slots)
			return err
		}
		slots = append(slots, &outputSlot{
			index:      i,
			mmapOffset: offset,
			length:     aligned,
			obj:        obj,
		})
		offset += aligned
	}
	v.outSlots = slots
	return nil
}

func (v *videoFD) allocCaptureSlotsLocked(count uint32) error {
	size := uint64(max(v.capSizeImage, calcFrameSize(v.capFourCC, v.capWidth, v.capHeight)))
	aligned, ok := pageRoundUp(size)
	if !ok {
		return linuxerr.EINVAL
	}
	slots := make([]*captureSlot, 0, count)
	offset := captureMmapBase
	for i := range count {
		backing, err := hostdev.CreateMemfdBacking("asl-video-cap", aligned)
		if err != nil {
			freePartialCap(slots)
			return err
		}
		obj, err := newMmapObject(uint64(0x1000+i), aligned, backing)
		if err != nil {
			_ = backing.Close()
			freePartialCap(slots)
			return err
		}
		slots = append(slots, &captureSlot{
			index:      i,
			mmapOffset: offset,
			length:     aligned,
			obj:        obj,
			tokenFD:    -1,
			fenceFD:    -1,
		})
		offset += aligned
	}
	v.capSlots = slots
	return nil
}

func freePartialOut(slots []*outputSlot) {
	for _, s := range slots {
		if s.obj != nil && s.obj.Backing != nil {
			_ = s.obj.Backing.Close()
		}
	}
}

func freePartialCap(slots []*captureSlot) {
	for _, s := range slots {
		if s.obj != nil && s.obj.Backing != nil {
			_ = s.obj.Backing.Close()
		}
	}
}

func (v *videoFD) ioctlQueryBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	idx := u32At(buf[:], 0)
	bufType := u32At(buf[:], 4)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if int(idx) >= len(v.outSlots) {
			return linuxerr.EINVAL
		}
		s := v.outSlots[idx]
		flags := slotStateFlags(s.mapped, s.queued, s.done)
		return writeBufferOut(ctx, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(v.capSlots) {
			return linuxerr.EINVAL
		}
		s := v.capSlots[idx]
		flags := slotStateFlags(s.mapped, s.queued, s.done)
		return writeBufferOut(ctx, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlQBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	idx := u32At(buf[:], 0)
	bufType := u32At(buf[:], 4)
	memory := u32At(buf[:], offBufMemory)
	if memory != v4l2MemoryMmap {
		return linuxerr.EINVAL
	}
	bytesUsed, dataOffset, err := readBufferBytesUsed(ctx, io, buf[:], bufType)
	if err != nil {
		return err
	}
	inFlags := u32At(buf[:], offBufFlags)
	tvSec := i64At(buf[:], offBufTimestamp)
	tvUsec := i64At(buf[:], offBufTimestamp+8)
	ptsUs := tvSec*1_000_000 + tvUsec

	v.mu.Lock()
	defer v.mu.Unlock()
	if v.fatalErr != nil {
		return v.fatalErr
	}
	if isOutputType(bufType) {
		return v.qbufOutputLocked(ctx, io, addr, buf[:], bufType, idx, bytesUsed, dataOffset, inFlags, ptsUs)
	}
	if isCaptureType(bufType) {
		return v.qbufCaptureLocked(ctx, io, addr, buf[:], bufType, idx)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) qbufOutputLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, idx, bytesUsed, dataOffset, inFlags uint32, ptsUs int64,
) error {
	if int(idx) >= len(v.outSlots) {
		return linuxerr.EINVAL
	}
	s := v.outSlots[idx]
	if s.queued {
		return linuxerr.EINVAL
	}
	if uint64(dataOffset)+uint64(bytesUsed) > s.length {
		return linuxerr.EINVAL
	}
	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = bytesUsed
	s.ptsUs = ptsUs
	s.flags = 0
	if inFlags&v4l2BufFlagKeyframe != 0 {
		s.flags |= videoInputFlagKeyframe
	}
	s.sequence = v.outSeq
	v.outSeq++
	if v.streamingOutput && v.decoderCreated {
		if err := v.sendOutputToHostLocked(ctx, s, dataOffset); err != nil {
			s.queued = false
			return err
		}
	}
	flags := slotStateFlags(s.mapped, s.queued, s.done)
	return writeBufferOut(ctx, io, addr, buf, bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
}

func (v *videoFD) qbufCaptureLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, idx uint32,
) error {
	if int(idx) >= len(v.capSlots) {
		return linuxerr.EINVAL
	}
	s := v.capSlots[idx]
	if s.queued {
		return linuxerr.EINVAL
	}
	s.closeHostFDs()
	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = 0
	if v.streamingCap && v.decoderCreated {
		if err := v.sendCaptureToHostLocked(ctx, s); err != nil {
			s.queued = false
			return err
		}
	}
	flags := slotStateFlags(s.mapped, s.queued, s.done)
	return writeBufferOut(ctx, io, addr, buf, bufType, 0, uint32(s.length), uint32(s.mmapOffset), flags, 0, s.sequence)
}

func (v *videoFD) sendOutputToHostLocked(ctx context.Context, s *outputSlot, dataOffset uint32) error {
	if s.sentHost || v.client == nil {
		return nil
	}
	obj := s.obj
	if obj == nil || obj.Backing == nil {
		return linuxerr.EINVAL
	}
	obj.IncRef()
	fd := obj.Backing.FD()
	client := v.client
	idx, length, flags, ptsUs := s.index, s.bytesUsed, s.flags, s.ptsUs
	s.sentHost = true
	v.mu.Unlock()
	err := client.queueInput(idx, dataOffset, length, flags, ptsUs, fd)
	obj.DecRef(ctx)
	v.mu.Lock()
	if err != nil {
		s.sentHost = false
	}
	return err
}

func (v *videoFD) sendCaptureToHostLocked(ctx context.Context, s *captureSlot) error {
	if s.sentHost || v.client == nil {
		return nil
	}
	cpuFD := -1
	var obj *mmapObject
	if s.mapped && s.obj != nil && s.obj.Backing != nil {
		obj = s.obj
		obj.IncRef()
		cpuFD = obj.Backing.FD()
	}
	client := v.client
	idx := s.index
	s.sentHost = true
	v.mu.Unlock()
	err := client.queueCapture(idx, cpuFD)
	if obj != nil {
		obj.DecRef(ctx)
	}
	v.mu.Lock()
	if err != nil {
		s.sentHost = false
	}
	return err
}

func (v *videoFD) ioctlDQBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := copyInStruct(t, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 4)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if !v.streamingOutput {
			return linuxerr.EINVAL
		}
		err := v.waitForReady(t, func() bool {
			return !v.streamingOutput || len(v.doneOutput) > 0 || v.fatalErr != nil
		})
		if err != nil {
			return err
		}
		if v.fatalErr != nil {
			return v.fatalErr
		}
		if !v.streamingOutput {
			return linuxerr.EINVAL
		}
		idx := v.doneOutput[0]
		v.doneOutput = v.doneOutput[1:]
		s := v.outSlots[idx]
		s.done = false
		flags := slotStateFlags(s.mapped, false, false)
		if s.errStatus != 0 {
			flags |= v4l2BufFlagError
		}
		put32(buf[:], 0, idx)
		return writeBufferOut(t, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
	}
	if isCaptureType(bufType) {
		return v.dqbufCaptureLocked(t, io, addr, buf[:], bufType)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) dqbufCaptureLocked(t *kernel.Task, io usermem.IO, addr hostarch.Addr, buf []byte, bufType uint32) error {
	if !v.streamingCap {
		return linuxerr.EINVAL
	}
	err := v.waitForReady(t, func() bool {
		return !v.streamingCap || len(v.doneCapture) > 0 || v.eosReached || v.fatalErr != nil
	})
	if err != nil {
		return err
	}
	if v.fatalErr != nil {
		return v.fatalErr
	}
	if !v.streamingCap {
		return linuxerr.EINVAL
	}
	if len(v.doneCapture) == 0 && v.eosReached {
		if v.lastBufSent {
			return linuxerr.EPIPE
		}
		for _, s := range v.capSlots {
			if s.queued {
				s.queued = false
				s.sentHost = false
				v.lastBufSent = true
				flags := slotStateFlags(s.mapped, false, false) | v4l2BufFlagLast
				put32(buf, 0, s.index)
				return writeBufferOut(t, io, addr, buf, bufType, 0, uint32(s.length), uint32(s.mmapOffset), flags, 0, v.capSeq)
			}
		}
		v.lastBufSent = true
		return linuxerr.EPIPE
	}
	idx := v.doneCapture[0]
	v.doneCapture = v.doneCapture[1:]
	s := v.capSlots[idx]
	s.done = false
	flags := slotStateFlags(s.mapped, false, false)
	if s.flags&videoInputFlagKeyframe != 0 {
		flags |= v4l2BufFlagKeyframe
	}
	if v.eosReached && len(v.doneCapture) == 0 && !v.lastBufSent {
		flags |= v4l2BufFlagLast
		v.lastBufSent = true
	}
	put32(buf, 0, idx)
	return writeBufferOut(t, io, addr, buf, bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
}
