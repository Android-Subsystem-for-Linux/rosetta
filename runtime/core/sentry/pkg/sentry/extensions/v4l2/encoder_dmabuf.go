//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (e *encoderFD) sendEncOutputToHostLocked(ctx context.Context, s *encOutputSlot) error {
	if s.sentHost || e.client == nil {
		return nil
	}
	if s.memory == v4l2MemoryMmap {
		return e.sendEncMmapInputLocked(s)
	}
	return e.sendEncDmaBufInputLocked(ctx, s)
}

func (e *encoderFD) sendEncMmapInputLocked(s *encOutputSlot) error {
	if !s.registered {
		if err := e.registerOutputSlotLocked(s); err != nil {
			return err
		}
	}
	pixfmt, _ := encPixFmtToWire(e.outFourCC)
	uvOff := e.outUVOffset
	length := s.bytesUsed
	if e.outFourCC == pixFmtNV12M {
		uvOff = uint32(s.uvMmapOffset)
		if length == 0 {
			length = uint32(s.length)
		} else {
			length = uvOff + s.uvBytesUsed
		}
	} else if length == 0 {
		length = e.outSizeImage
	}
	params := encQueueInputParams{
		bufIndex:  s.index,
		inputKind: encInputKindMemfd,
		length:    length,
		strideY:   e.outStrideY,
		strideUV:  e.outStrideUV,
		uvOffset:  uvOff,
		pixfmt:    pixfmt,
		flags:     s.flags,
		ptsUs:     s.ptsUs,
	}
	client := e.client
	s.sentHost = true
	e.mu.Unlock()
	err := client.queueEncInput(params)
	e.mu.Lock()
	if err != nil {
		s.sentHost = false
	}
	return err
}

func (e *encoderFD) sendEncDmaBufInputLocked(ctx context.Context, s *encOutputSlot) error {
	if s.dmabufFile == nil {
		return linuxerr.EINVAL
	}
	dmabufFile := s.dmabufFile
	dmabufFile.IncRef()
	defer dmabufFile.DecRef(ctx)

	pixfmt, _ := encPixFmtToWire(e.outFourCC)
	uvOff := e.outUVOffset
	if s.uvDataOffset > 0 {
		uvOff = s.uvDataOffset
	}
	length := s.bytesUsed
	if length == 0 {
		length = e.outSizeImage
	}
	params := encQueueInputParams{
		bufIndex: s.index,
		length:   length,
		strideY:  e.outStrideY,
		strideUV: e.outStrideUV,
		uvOffset: uvOff,
		pixfmt:   pixfmt,
		flags:    s.flags,
		ptsUs:    s.ptsUs,
	}
	if gpu, ok := dmabufFile.Impl().(hostdev.GpuExportableDmaBuf); ok {
		if _, _, hasCPU := gpu.CPUMemfdBacking(); !hasCPU {
			s.gpuBuf = gpu
		}
	}
	client := e.client
	broker := e.dev.broker
	consumerKey := e.consumerKey()
	s.sentHost = true
	e.mu.Unlock()

	err := dispatchEncDmaBufInput(client, broker, consumerKey, dmabufFile.Impl(), params)

	e.mu.Lock()
	if err != nil {
		s.sentHost = false
		s.gpuBuf = nil
		return err
	}
	return nil
}

func dispatchEncDmaBufInput(
	client *codecClient,
	broker *hostdev.AhbBroker,
	consumerKey string,
	impl vfs.FileDescriptionImpl,
	params encQueueInputParams,
) error {
	// 1. 0-hop local CodecTrade frame (/dev/video32 -> /dev/video33).
	if local, ok := impl.(hostdev.LocalCodecFrameDmaBuf); ok {
		if frameHandle, hasLocal := local.LocalCodecFrameHandle(); hasLocal {
			return sendLocalCodecFrameInput(client, impl, frameHandle, params)
		}
	}

	// 2. virtgpu PRIME dma-buf (3D ColorBuffer via AhbBroker or dumb buffer via CPU memfd).
	if gpu, ok := impl.(hostdev.GpuExportableDmaBuf); ok {
		if memfd, size, hasCPU := gpu.CPUMemfdBacking(); hasCPU {
			return sendCPUMemfdInput(client, memfd, size, params)
		}
		return sendGpuExportedAhbInput(client, broker, consumerKey, gpu, params)
	}

	// 3. CPU-backed dma-buf (e.g. camera CPU_MEMFD post-STREAMON EXPBUF).
	if cpu, ok := impl.(hostdev.CPUBackingDmaBuf); ok {
		if memfd, size, hasCPU := cpu.CPUMemfdBacking(); hasCPU {
			return sendCPUMemfdInput(client, memfd, size, params)
		}
	}

	// 4. Cross-process pooled AHB dma-buf (e.g. camera HW_AHB).
	if pooled, ok := impl.(hostdev.PooledExternalDmaBuf); ok {
		return sendPooledAhbInput(client, consumerKey, pooled, params)
	}
	return linuxerr.EINVAL
}

func sendLocalCodecFrameInput(client *codecClient, impl vfs.FileDescriptionImpl, frameHandle uint32, params encQueueInputParams) error {
	params.inputKind = encInputKindLocalFrame
	params.localFrameHandle = frameHandle
	fenceFD := -1
	if ext, ok := impl.(hostdev.ExternalDmaBuf); ok {
		var err error
		fenceFD, err = ext.DupAcquireFenceFD()
		if err != nil {
			return err
		}
	}
	if fenceFD >= 0 {
		defer func() { _ = unix.Close(fenceFD) }()
		params.flags |= encInputFlagHasFence
		return client.queueEncInput(params, fenceFD)
	}
	return client.queueEncInput(params)
}

func sendCPUMemfdInput(client *codecClient, memfd int, size uint64, params encQueueInputParams) error {
	params.inputKind = encInputKindMemfd
	if params.length == 0 || uint64(params.length) > size {
		params.length = uint32(size)
	}
	return client.queueEncInput(params, memfd)
}

func sendPooledAhbInput(client *codecClient, consumerKey string, pooled hostdev.PooledExternalDmaBuf, params encQueueInputParams) error {
	lease, err := pooled.EnsureLeasedToPeer(consumerKey, client.attachAhbProducer)
	if err != nil {
		return err
	}
	applyLeaseToEncParams(&params, lease)
	fenceFD, err := pooled.DupAcquireFenceFD()
	if err != nil {
		return err
	}
	if fenceFD >= 0 {
		defer func() { _ = unix.Close(fenceFD) }()
		params.flags |= encInputFlagHasFence
		return client.queueEncInput(params, fenceFD)
	}
	return client.queueEncInput(params)
}

func sendGpuExportedAhbInput(
	client *codecClient,
	broker *hostdev.AhbBroker,
	consumerKey string,
	gpu hostdev.GpuExportableDmaBuf,
	params encQueueInputParams,
) error {
	if broker == nil {
		return linuxerr.ENODEV
	}
	acquireFD, err := gpu.SnapshotImplicitWriteFenceFD()
	if err != nil {
		return err
	}
	if acquireFD >= 0 {
		defer func() { _ = unix.Close(acquireFD) }()
	}
	prodKey := gpu.ProducerKey()
	var lease hostdev.AhbLease
	var ch hostdev.AhbChannel
	for attempt := range 2 {
		ch, err = broker.EnsureChannel(prodKey, consumerKey, gpu.AttachAhbConsumer, client.attachAhbProducer)
		if err != nil {
			return err
		}
		lease, err = gpu.ExportToAhbPeer(ch.ProducerPeerID, acquireFD)
		if err == nil {
			break
		}
		if attempt == 0 && isStalePeerError(err) {
			broker.InvalidatePair(prodKey, consumerKey)
			continue
		}
		return err
	}
	lease.PeerChannelID = ch.ConsumerChannelID
	applyLeaseToEncParams(&params, lease)
	if acquireFD >= 0 {
		params.flags |= encInputFlagHasFence
		return client.queueEncInput(params, acquireFD)
	}
	return client.queueEncInput(params)
}

func applyLeaseToEncParams(params *encQueueInputParams, lease hostdev.AhbLease) {
	params.inputKind = encInputKindAhbPool
	params.peerChannelID = lease.PeerChannelID
	params.poolID = lease.PoolID
	params.bufID = lease.BufID
	params.generation = lease.Generation
	if wireFmt, ok := encPixFmtToWire(lease.FourCC); ok {
		params.pixfmt = wireFmt
	}
}

func (e *encoderFD) sendEncCaptureToHostLocked(s *encCaptureSlot) error {
	if s.sentHost || e.client == nil {
		return nil
	}
	if !s.registered {
		if err := e.registerCaptureSlotLocked(s); err != nil {
			return err
		}
	}
	client := e.client
	idx := s.index
	s.sentHost = true
	e.mu.Unlock()
	err := client.queueEncCapture(idx)
	e.mu.Lock()
	if err != nil {
		s.sentHost = false
	}
	return err
}

func (e *encoderFD) registerOutputSlotLocked(s *encOutputSlot) error {
	if s.registered || s.obj == nil || s.obj.Backing == nil || e.client == nil {
		return nil
	}
	obj := s.obj
	obj.IncRef()
	fd := obj.Backing.FD()
	idx, sz := s.index, uint32(s.length)
	client := e.client
	e.mu.Unlock()
	err := client.registerEncSlot(videoEncCmdRegisterOutputSlot, idx, sz, fd)
	obj.DecRef(context.Background())
	e.mu.Lock()
	if err != nil {
		return err
	}
	s.registered = true
	return nil
}

func (e *encoderFD) registerCaptureSlotLocked(s *encCaptureSlot) error {
	if s.registered || s.obj == nil || s.obj.Backing == nil || e.client == nil {
		return nil
	}
	obj := s.obj
	obj.IncRef()
	fd := obj.Backing.FD()
	idx, sz := s.index, uint32(s.length)
	client := e.client
	e.mu.Unlock()
	err := client.registerEncSlot(videoEncCmdRegisterCaptureSlot, idx, sz, fd)
	obj.DecRef(context.Background())
	e.mu.Lock()
	if err != nil {
		return err
	}
	s.registered = true
	return nil
}

func (e *encoderFD) ensureEncoderLocked() error {
	for e.creatingEncoder {
		done := e.createDone
		e.mu.Unlock()
		<-done
		e.mu.Lock()
	}
	if e.encoderCreated {
		return nil
	}
	c, ok := e.findEncCapLocked(e.capFourCC)
	if !ok {
		return linuxerr.EINVAL
	}
	pixfmt, ok := encPixFmtToWire(e.outFourCC)
	if !ok {
		return linuxerr.EINVAL
	}
	fpsNum, fpsDen := e.fpsWireLocked()
	profile, level := e.h264Profile, e.h264Level
	if c.codecID == codecHEVC {
		profile, level = e.hevcProfile, e.hevcLevel
	}
	colorStd, colorXfer, colorRange := v4l2ColorToWire(e.color)
	uvOff := e.outUVOffset
	if e.outFourCC == pixFmtNV12M && len(e.outSlots) > 0 && e.outSlots[0].uvMmapOffset > 0 {
		uvOff = uint32(e.outSlots[0].uvMmapOffset)
	}
	req := encCreateParams{
		codecID: c.codecID, pixfmt: pixfmt,
		width: e.outWidth, height: e.outHeight,
		strideY: e.outStrideY, strideUV: e.outStrideUV, uvOffset: uvOff,
		bitrate: e.bitrate, bitrateMode: e.bitrateMode,
		fpsNum: fpsNum, fpsDen: fpsDen, gopSize: e.gopSize,
		profile: profile, level: level, prependSPSPPS: e.prependSPSPPS,
		colorStd: colorStd, colorXfer: colorXfer, colorRange: colorRange,
	}
	client := e.client
	if client == nil {
		return linuxerr.EPIPE
	}
	done := make(chan struct{})
	e.creatingEncoder = true
	e.createDone = done
	e.mu.Unlock()
	err := client.createEncoder(req)
	e.mu.Lock()
	e.creatingEncoder = false
	e.createDone = nil
	close(done)
	if err != nil {
		return err
	}
	if e.client != client {
		return linuxerr.EPIPE
	}
	e.encoderCreated = true
	return nil
}

func (e *encoderFD) destroyEncoderLocked() {
	for e.creatingEncoder {
		done := e.createDone
		e.mu.Unlock()
		<-done
		e.mu.Lock()
	}
	if !e.encoderCreated || e.client == nil {
		return
	}
	client := e.client
	e.encoderCreated = false
	for _, s := range e.outSlots {
		s.registered = false
	}
	for _, s := range e.capSlots {
		s.registered = false
	}
	e.mu.Unlock()
	_ = client.destroyEnc()
	e.mu.Lock()
}
