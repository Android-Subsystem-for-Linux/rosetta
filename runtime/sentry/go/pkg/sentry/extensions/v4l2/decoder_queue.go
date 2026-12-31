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

func (v *videoFD) ioctlReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeRequestBuffers]byte
	count, bufType, memory, err := readReqBufs(ctx, io, addr, buf[:])
	if err != nil {
		return err
	}
	if memory != v4l2MemoryMmap {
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
		return writeReqBufs(ctx, io, addr, buf[:], uint32(len(v.outSlots)), v4l2BufCapSupportsMmap)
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
		return writeReqBufs(ctx, io, addr, buf[:], uint32(len(v.capSlots)), v4l2BufCapSupportsMmap)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) freeOutputSlotsLocked(ctx context.Context) {
	for _, s := range v.outSlots {
		s.decRefObj(ctx)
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
			s.decRefObj(ctx)
		}
		v.mu.Lock()
		return
	}
	for _, s := range oldSlots {
		s.decRefObj(ctx)
	}
}

func (v *videoFD) allocOutputSlotsLocked(count uint32) error {
	aligned, ok := hostdev.HostPageRoundUp(uint64(max(v.outSizeImage, defaultOutBufSz)))
	if !ok {
		return linuxerr.EINVAL
	}
	base, err := allocQueueSlots(count, outputMmapBase, aligned, "asl-video-in", 1)
	if err != nil {
		return err
	}
	slots := make([]*outputSlot, len(base))
	for i := range base {
		slots[i] = &outputSlot{queueSlot: base[i]}
	}
	v.outSlots = slots
	return nil
}

func (v *videoFD) allocCaptureSlotsLocked(count uint32) error {
	aligned, ok := hostdev.HostPageRoundUp(uint64(max(v.capSizeImage, calcFrameSize(v.capFourCC, v.capWidth, v.capHeight))))
	if !ok {
		return linuxerr.EINVAL
	}
	base, err := allocQueueSlots(count, captureMmapBase, aligned, "asl-video-cap", 0x1000)
	if err != nil {
		return err
	}
	slots := make([]*captureSlot, len(base))
	for i := range base {
		slots[i] = &captureSlot{queueSlot: base[i], fenceFD: -1}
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
		return s.writeBufferAt(ctx, io, addr, buf[:], bufType, v4l2BufFlagTimestampCopy, 0, s.dataOffset, s.bytesUsed, s.ptsUs, s.sequence)
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(v.capSlots) {
			return linuxerr.EINVAL
		}
		s := v.capSlots[idx]
		return s.writeBuffer(ctx, io, addr, buf[:], bufType, v4l2BufFlagTimestampCopy, 0, s.bytesUsed, s.ptsUs, s.sequence)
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
	if s.queued || uint64(bytesUsed) > s.length || validatePlaneOffset(dataOffset, bytesUsed) != nil {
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
	if v.streamingOutput && v.sessionCreated {
		if err := v.sendOutputToHostLocked(ctx, s, dataOffset); err != nil {
			if s.sequence == seq {
				s.queued = false
			}
			return err
		}
	}
	return s.writeBufferAt(ctx, io, addr, buf, bufType, v4l2BufFlagTimestampCopy, 0, s.dataOffset, s.bytesUsed, s.ptsUs, s.sequence)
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
	return s.queueCaptureLocked(ctx, io, addr, buf, bufType, v4l2BufFlagTimestampCopy,
		v.streamingCap && v.sessionCreated, func() error { return v.sendCaptureToHostLocked(ctx, s) })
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
	idx, payloadLen, flags, ptsUs := s.index, s.bytesUsed-dataOffset, s.flags, s.ptsUs
	s.sentHost = true
	v.mu.Unlock()
	err := client.queueInput(idx, dataOffset, payloadLen, flags, ptsUs, fd)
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
		idx, err := v.popDoneOutputLocked(t)
		if err != nil {
			return err
		}
		s := v.outSlots[idx]
		s.done = false
		var extra uint32
		if s.errStatus != 0 {
			extra = v4l2BufFlagError
		}
		hostdev.Put32(buf[:], 0, idx)
		return s.writeBufferAt(t, io, addr, buf[:], bufType, v4l2BufFlagTimestampCopy, extra, s.dataOffset, s.bytesUsed, s.ptsUs, s.sequence)
	}
	if isCaptureType(bufType) {
		return v.dqbufCaptureLocked(
			t, io, addr, buf[:], bufType,
			func() int { return len(v.capSlots) },
			func(i int) (*queueSlot, int64, uint32) {
				s := v.capSlots[i]
				return &s.queueSlot, s.ptsUs, s.flags
			},
			func(f uint32) (bool, bool) { return f&videoInputFlagKeyframe != 0, false },
		)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		return streamOnM2MQueueLocked(&v.streamingOutput, nil, func() int { return len(v.outSlots) }, v.ensureDecoderLocked, nil, func(i int) error {
			if s := v.outSlots[i]; s.queued && !s.sentHost {
				return v.sendOutputToHostLocked(ctx, s, s.dataOffset)
			}
			return nil
		})
	}
	if isCaptureType(bufType) {
		return streamOnM2MQueueLocked(&v.streamingCap, &v.lastBufSent, func() int { return len(v.capSlots) }, v.ensureDecoderLocked, nil, func(i int) error {
			if s := v.capSlots[i]; s.queued && !s.sentHost {
				return v.sendCaptureToHostLocked(ctx, s)
			}
			return nil
		})
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	bufType, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}

	v.mu.Lock()
	if isOutputType(bufType) {
		for _, s := range v.outSlots {
			s.dataOffset = 0
			s.resetQueueState()
		}
		client, shouldFlush := v.beginStreamOffLocked(true)
		v.mu.Unlock()
		if shouldFlush {
			_ = client.flush()
		}
		v.wq.Notify(waiter.WritableEvents | waiter.ReadableEvents)
		return nil
	}
	if isCaptureType(bufType) {
		var toRelease []uint32
		for _, s := range v.capSlots {
			if s.frameHandle != 0 {
				toRelease = append(toRelease, s.index)
			}
			s.closeHostFDs()
			s.resetQueueState()
		}
		client, _ := v.beginStreamOffLocked(false)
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
	bufType, idx, plane, flags, err := readExpBufRequest(t, io, addr, buf[:])
	if err != nil {
		return err
	}
	if !isCaptureType(bufType) || plane != 0 {
		return linuxerr.EINVAL
	}

	v.mu.Lock()
	if int(idx) >= len(v.capSlots) {
		v.mu.Unlock()
		return linuxerr.EINVAL
	}
	s := v.capSlots[idx]
	fenceFD, err := dupOptFenceFD(s.fenceFD)
	if err != nil {
		v.mu.Unlock()
		return err
	}
	params := videoDmaBufParams{
		openFlags:   expBufOpenFlags(flags),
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
		fenceFD:     fenceFD,
	}
	if params.fourcc == 0 {
		params.fourcc = v.capFourCC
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
	desc, err := newVideoDmaBufFD(t, params)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return hostdev.InstallFDAndCopyOut(t, io, addr, buf[:], len(buf), 16, desc, kernel.FDFlags{CloseOnExec: flags&linux.O_CLOEXEC != 0})
}
