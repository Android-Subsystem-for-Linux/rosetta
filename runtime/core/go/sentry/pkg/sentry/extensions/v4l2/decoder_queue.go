//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func (v *videoFD) ioctlReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeRequestBuffers]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	count := min(hostdev.U32At(buf[:], 0), maxQueueSlots)
	bufType := hostdev.U32At(buf[:], 4)
	if hostdev.U32At(buf[:], 8) != v4l2MemoryMmap {
		return linuxerr.EINVAL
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
		hostdev.Put32(buf[:], 0, uint32(len(v.outSlots)))
		hostdev.Put32(buf[:], 12, v4l2BufCapSupportsMmap)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	}
	if isCaptureType(bufType) {
		for {
			if v.streamingCap {
				return linuxerr.EBUSY
			}
			if len(v.capSlots) == 0 {
				break
			}
			v.freeCaptureSlotsLocked(ctx)
		}
		if count > 0 {
			if err := v.allocCaptureSlotsLocked(count); err != nil {
				return err
			}
		}
		hostdev.Put32(buf[:], 0, uint32(len(v.capSlots)))
		hostdev.Put32(buf[:], 12, v4l2BufCapSupportsMmap)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
	oldSlots := v.capSlots
	client := v.client
	var toRelease []uint32
	for _, s := range oldSlots {
		if s.frameHandle != 0 && client != nil {
			toRelease = append(toRelease, s.index)
		}
		s.closeHostFDs()
	}
	v.capSlots = nil
	v.doneCapture = nil
	v.captureMapped = false
	if len(toRelease) > 0 {
		v.mu.Unlock()
		for _, idx := range toRelease {
			client.releaseCapture(idx)
		}
		for _, s := range oldSlots {
			if s.obj != nil {
				s.obj.DecRef(ctx)
			}
		}
		v.mu.Lock()
		return
	}
	for _, s := range oldSlots {
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
}

func (v *videoFD) allocOutputSlotsLocked(count uint32) error {
	aligned, ok := hostdev.PageRoundUp(uint64(max(v.outSizeImage, defaultOutBufSz)))
	if !ok {
		return linuxerr.EINVAL
	}
	slots := make([]*outputSlot, 0, count)
	offset := outputMmapBase
	for i := range count {
		obj, err := allocMemfdMmapObject("asl-video-in", uint64(i+1), aligned)
		if err != nil {
			for _, s := range slots {
				s.obj.DecRef(context.Background())
			}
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
	aligned, ok := hostdev.PageRoundUp(uint64(max(v.capSizeImage, calcFrameSize(v.capFourCC, v.capWidth, v.capHeight))))
	if !ok {
		return linuxerr.EINVAL
	}
	slots := make([]*captureSlot, 0, count)
	offset := captureMmapBase
	for i := range count {
		obj, err := allocMemfdMmapObject("asl-video-cap", uint64(0x1000+i), aligned)
		if err != nil {
			for _, s := range slots {
				s.obj.DecRef(context.Background())
			}
			return err
		}
		slots = append(slots, &captureSlot{
			index:      i,
			mmapOffset: offset,
			length:     aligned,
			obj:        obj,
			fenceFD:    -1,
		})
		offset += aligned
	}
	v.capSlots = slots
	return nil
}

func (v *videoFD) ioctlQueryBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if int(idx) >= len(v.outSlots) {
			return linuxerr.EINVAL
		}
		s := v.outSlots[idx]
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
		return writeBufferOut(ctx, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(v.capSlots) {
			return linuxerr.EINVAL
		}
		s := v.capSlots[idx]
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
		return writeBufferOut(ctx, io, addr, buf[:], bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlQBuf(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeBuffer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)
	if hostdev.U32At(buf[:], offBufMemory) != v4l2MemoryMmap {
		return linuxerr.EINVAL
	}
	planes, err := readBufferPlanes(ctx, io, buf[:], bufType)
	if err != nil {
		return err
	}
	inFlags := hostdev.U32At(buf[:], offBufFlags)
	ptsUs := hostdev.I64At(buf[:], offBufTimestamp)*1_000_000 + hostdev.I64At(buf[:], offBufTimestamp+8)

	v.mu.Lock()
	defer v.mu.Unlock()
	if v.fatalErr != nil {
		return v.fatalErr
	}
	if isOutputType(bufType) {
		return v.qbufOutputLocked(ctx, io, addr, buf[:], bufType, idx, planes[0].bytesUsed, planes[0].dataOffset, inFlags, ptsUs)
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
	if s.queued || uint64(dataOffset)+uint64(bytesUsed) > s.length {
		return linuxerr.EINVAL
	}
	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = bytesUsed
	s.dataOffset = dataOffset
	s.ptsUs = ptsUs
	s.flags = 0
	if inFlags&v4l2BufFlagKeyframe != 0 {
		s.flags |= videoInputFlagKeyframe
	}
	seq := v.outSeq
	s.sequence = seq
	v.outSeq++
	if v.streamingOutput && v.decoderCreated {
		if err := v.sendOutputToHostLocked(ctx, s, dataOffset); err != nil {
			if s.sequence == seq {
				s.queued = false
			}
			return err
		}
	}
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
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
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, s.queued, s.done)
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
	seq := s.sequence
	idx, length, flags, ptsUs := s.index, s.bytesUsed, s.flags, s.ptsUs
	s.sentHost = true
	v.mu.Unlock()
	err := client.queueInput(idx, dataOffset, length, flags, ptsUs, fd)
	obj.DecRef(ctx)
	v.mu.Lock()
	if err != nil && s.sequence == seq {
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
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 4)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if !v.streamingOutput {
			return linuxerr.EINVAL
		}
		err := waitForQueueReady(t, &v.mu, &v.wq, v.nonBlocking(), func() bool {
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
		flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false)
		if s.errStatus != 0 {
			flags |= v4l2BufFlagError
		}
		hostdev.Put32(buf[:], 0, idx)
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
	err := waitForQueueReady(t, &v.mu, &v.wq, v.nonBlocking(), func() bool {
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
				flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false) | v4l2BufFlagLast
				hostdev.Put32(buf, 0, s.index)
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
	flags := slotStateFlags(v4l2BufFlagTimestampCopy, s.mapped, false, false)
	if s.flags&videoInputFlagKeyframe != 0 {
		flags |= v4l2BufFlagKeyframe
	}
	if v.eosReached && len(v.doneCapture) == 0 && !v.lastBufSent {
		flags |= v4l2BufFlagLast
		v.lastBufSent = true
	}
	hostdev.Put32(buf, 0, idx)
	return writeBufferOut(t, io, addr, buf, bufType, s.bytesUsed, uint32(s.length), uint32(s.mmapOffset), flags, s.ptsUs, s.sequence)
}

func (v *videoFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if len(v.outSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingOutput {
			return nil
		}
		if err := v.ensureDecoderLocked(); err != nil {
			return err
		}
		if len(v.outSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingOutput {
			return nil
		}
		v.streamingOutput = true
		for i := 0; v.streamingOutput && i < len(v.outSlots); i++ {
			if s := v.outSlots[i]; s.queued && !s.sentHost {
				if err := v.sendOutputToHostLocked(ctx, s, s.dataOffset); err != nil {
					v.streamingOutput = false
					return err
				}
			}
		}
		return nil
	}
	if isCaptureType(bufType) {
		if len(v.capSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingCap {
			return nil
		}
		if err := v.ensureDecoderLocked(); err != nil {
			return err
		}
		if len(v.capSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingCap {
			return nil
		}
		v.streamingCap = true
		v.lastBufSent = false
		for i := 0; v.streamingCap && i < len(v.capSlots); i++ {
			if s := v.capSlots[i]; s.queued && !s.sentHost {
				if err := v.sendCaptureToHostLocked(ctx, s); err != nil {
					v.streamingCap = false
					return err
				}
			}
		}
		return nil
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)

	v.mu.Lock()
	if isOutputType(bufType) {
		v.streamingOutput = false
		for _, s := range v.outSlots {
			s.queued, s.sentHost, s.done = false, false, false
		}
		v.doneOutput = nil
		v.draining, v.eosReached, v.lastBufSent = false, false, false
		shouldFlush := v.decoderCreated && v.client != nil
		client := v.client
		v.mu.Unlock()
		if shouldFlush {
			_ = client.flush()
		}
		v.wq.Notify(waiter.WritableEvents | waiter.ReadableEvents)
		return nil
	}
	if isCaptureType(bufType) {
		v.streamingCap = false
		client := v.client
		var toRelease []uint32
		for _, s := range v.capSlots {
			if s.frameHandle != 0 {
				toRelease = append(toRelease, s.index)
			}
			s.closeHostFDs()
			s.queued, s.sentHost, s.done = false, false, false
		}
		v.doneCapture = nil
		v.eosReached, v.lastBufSent = false, false
		v.mu.Unlock()
		if client != nil {
			client.releaseCapture(0xffffffff)
			for _, idx := range toRelease {
				client.releaseCapture(idx)
			}
		}
		v.wq.Notify(waiter.ReadableEvents)
		return nil
	}
	v.mu.Unlock()
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlExpBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeExportBuffer]byte
	if err := hostdev.CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	idx := hostdev.U32At(buf[:], 4)
	plane := hostdev.U32At(buf[:], 8)
	flags := hostdev.U32At(buf[:], 12)
	if !isCaptureType(bufType) || plane != 0 {
		return linuxerr.EINVAL
	}

	v.mu.Lock()
	if int(idx) >= len(v.capSlots) {
		v.mu.Unlock()
		return linuxerr.EINVAL
	}
	s := v.capSlots[idx]
	params := videoDmaBufParams{
		frameHandle: s.frameHandle,
		poolID:      s.poolID,
		bufID:       s.bufID,
		generation:  s.generation,
		width:       max(s.width, v.capWidth),
		height:      max(s.height, v.capHeight),
		fourcc:      s.fourcc,
		size:        uint64(max(s.bytesUsed, v.capSizeImage)),
		cpuReady:    s.cpuReady,
		socketPath:  v.dev.socketPath,
		client:      v.client,
		broker:      v.dev.broker,
		fallbackObj: s.obj,
		fenceFD:     -1,
	}
	if params.fourcc == 0 {
		params.fourcc = v.capFourCC
	}
	if s.fenceFD >= 0 {
		var err error
		params.fenceFD, err = unix.FcntlInt(uintptr(s.fenceFD), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			v.mu.Unlock()
			return err
		}
	}
	if params.fallbackObj != nil {
		params.fallbackObj.IncRef()
	}
	v.mu.Unlock()
	defer func() {
		if params.fallbackObj != nil {
			params.fallbackObj.DecRef(t)
		}
	}()
	params.openFlags = uint32(linux.O_RDWR)
	if flags&linux.O_ACCMODE != 0 {
		params.openFlags = flags & linux.O_ACCMODE
	}
	desc, err := newVideoDmaBufFD(t, params)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return hostdev.InstallFDAndCopyOut(t, io, addr, buf[:], len(buf), 16, desc, kernel.FDFlags{CloseOnExec: flags&linux.O_CLOEXEC != 0})
}
