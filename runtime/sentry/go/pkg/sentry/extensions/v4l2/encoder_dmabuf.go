//go:build linux || android

package v4l2

import (
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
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
	payloadLen := e.outSizeImage
	if s.bytesUsed > 0 {
		payloadLen = s.bytesUsed - s.dataOffset
	}
	params := encQueueInputParams{
		bufIndex:   s.index,
		inputKind:  encInputKindMemfd,
		length:     payloadLen,
		dataOffset: s.dataOffset,
		strideY:    e.outStrideY,
		strideUV:   e.outStrideUV,
		uvOffset:   uvOff,
		pixfmt:     pixfmt,
		flags:      s.flags,
		ptsUs:      s.ptsUs,
	}
	client := e.client
	seq := s.sequence
	s.sentHost = true
	e.mu.Unlock()
	err := client.queueEncInput(params)
	e.mu.Lock()
	if err != nil && s.sequence == seq {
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
	var payloadLen uint32
	if s.bytesUsed > 0 {
		payloadLen = s.bytesUsed - s.dataOffset
	}
	params := encQueueInputParams{
		bufIndex:   s.index,
		length:     payloadLen,
		dataOffset: s.dataOffset,
		strideY:    e.outStrideY,
		strideUV:   e.outStrideUV,
		uvOffset:   uvOff,
		pixfmt:     pixfmt,
		flags:      s.flags,
		ptsUs:      s.ptsUs,
	}
	if gpu, ok := dmabufFile.Impl().(hostdev.GpuExportableDmaBuf); ok {
		if _, _, rel, hasCPU := gpu.CPUMemfdBacking(); !hasCPU {
			s.gpuBuf = gpu
		} else if rel != nil {
			rel()
		}
	}
	client := e.client
	broker := e.dev.broker
	consumerKey := e.consumerKey()
	seq := s.sequence
	s.sentHost = true
	e.mu.Unlock()

	err := dispatchEncDmaBufInput(client, broker, consumerKey, dmabufFile.Impl(), params)

	e.mu.Lock()
	if err != nil {
		if s.sequence == seq {
			s.sentHost = false
			s.gpuBuf = nil
		}
		return err
	}
	return nil
}

// validateEncDmaBufPlane rejects non-zero byte offsets on opaque AHB dma-bufs and checks
// bytesused against backing size on CPU-memfd-backed dma-bufs synchronously at VIDIOC_QBUF.
func validateEncDmaBufPlane(impl vfs.FileDescriptionImpl, dataOffset, bytesUsed uint32) error {
	if local, ok := impl.(hostdev.LocalCodecFrameDmaBuf); ok {
		if _, hasLocal := local.LocalCodecFrameHandle(); hasLocal {
			if dataOffset != 0 {
				return linuxerr.EINVAL
			}
			return nil
		}
	}
	if gpu, ok := impl.(hostdev.GpuExportableDmaBuf); ok {
		if _, size, rel, hasCPU := gpu.CPUMemfdBacking(); hasCPU {
			if rel != nil {
				rel()
			}
			if uint64(bytesUsed) > size {
				return linuxerr.EINVAL
			}
			return nil
		}
		if dataOffset != 0 {
			return linuxerr.EINVAL
		}
		return nil
	}
	if cpu, ok := impl.(hostdev.CPUBackingDmaBuf); ok {
		if _, size, rel, hasCPU := cpu.CPUMemfdBacking(); hasCPU {
			if rel != nil {
				rel()
			}
			if uint64(bytesUsed) > size {
				return linuxerr.EINVAL
			}
			return nil
		}
	}
	if _, ok := impl.(hostdev.PooledExternalDmaBuf); ok {
		if dataOffset != 0 {
			return linuxerr.EINVAL
		}
		return nil
	}
	return linuxerr.EINVAL
}

func dispatchEncDmaBufInput(
	client *codecClient,
	broker *hostdev.AhbBroker,
	consumerKey string,
	impl vfs.FileDescriptionImpl,
	params encQueueInputParams,
) error {
	// 1. 0-hop local CodecService frame (/dev/video32 -> /dev/video33).
	if local, ok := impl.(hostdev.LocalCodecFrameDmaBuf); ok {
		if frameHandle, hasLocal := local.LocalCodecFrameHandle(); hasLocal {
			return sendLocalCodecFrameInput(client, impl, frameHandle, params)
		}
	}

	// 2. virtgpu PRIME dma-buf (3D ColorBuffer via AhbBroker or dumb buffer via CPU memfd).
	if gpu, ok := impl.(hostdev.GpuExportableDmaBuf); ok {
		if memfd, size, rel, hasCPU := gpu.CPUMemfdBacking(); hasCPU {
			if rel != nil {
				defer rel()
			}
			return sendCPUMemfdInput(client, memfd, size, params)
		}
		return sendGpuExportedAhbInput(client, broker, consumerKey, gpu, params)
	}

	// 3. CPU-backed dma-buf (e.g. camera CPU_MEMFD post-STREAMON EXPBUF).
	if cpu, ok := impl.(hostdev.CPUBackingDmaBuf); ok {
		if memfd, size, rel, hasCPU := cpu.CPUMemfdBacking(); hasCPU {
			if rel != nil {
				defer rel()
			}
			return sendCPUMemfdInput(client, memfd, size, params)
		}
	}

	// 4. Cross-process pooled AHB dma-buf (e.g. camera HW_AHB).
	if pooled, ok := impl.(hostdev.PooledExternalDmaBuf); ok {
		return sendPooledAhbInput(client, consumerKey, pooled, params)
	}
	return linuxerr.EINVAL
}

func queueEncInputWithOptFence(client *codecClient, params encQueueInputParams, fenceFD int) error {
	if fenceFD >= 0 {
		params.flags |= encInputFlagHasFence
		return client.queueEncInput(params, fenceFD)
	}
	return client.queueEncInput(params)
}

func sendLocalCodecFrameInput(client *codecClient, impl vfs.FileDescriptionImpl, frameHandle uint32, params encQueueInputParams) error {
	if params.dataOffset != 0 {
		return linuxerr.EINVAL
	}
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
	}
	return queueEncInputWithOptFence(client, params, fenceFD)
}

func sendCPUMemfdInput(client *codecClient, memfd int, size uint64, params encQueueInputParams) error {
	params.inputKind = encInputKindMemfd
	if uint64(params.dataOffset) >= size {
		return linuxerr.EINVAL
	}
	avail := size - uint64(params.dataOffset)
	if params.length == 0 {
		params.length = uint32(min(avail, math.MaxUint32))
	} else if uint64(params.length) > avail {
		return linuxerr.EINVAL
	}
	return client.queueEncInput(params, memfd)
}

func sendPooledAhbInput(client *codecClient, consumerKey string, pooled hostdev.PooledExternalDmaBuf, params encQueueInputParams) error {
	if params.dataOffset != 0 {
		return linuxerr.EINVAL
	}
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
	}
	return queueEncInputWithOptFence(client, params, fenceFD)
}

func sendGpuExportedAhbInput(
	client *codecClient,
	broker *hostdev.AhbBroker,
	consumerKey string,
	gpu hostdev.GpuExportableDmaBuf,
	params encQueueInputParams,
) error {
	if params.dataOffset != 0 {
		return linuxerr.EINVAL
	}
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
	lease, err := leaseWithAhbRetry(broker, gpu.ProducerKey(), consumerKey, gpu.AttachAhbConsumer, client.attachAhbProducer, func(peerID uint64) (hostdev.AhbLease, error) {
		return gpu.ExportToAhbPeer(peerID, acquireFD)
	})
	if err != nil {
		return err
	}
	applyLeaseToEncParams(&params, lease)
	return queueEncInputWithOptFence(client, params, acquireFD)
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

func (e *encoderFD) registerSlotLocked(s *queueSlot, registered *bool, rpc func(*codecClient, uint32, uint32, int) error) error {
	if *registered || s.obj == nil || s.obj.Backing == nil || e.client == nil {
		return nil
	}
	obj := s.obj
	obj.IncRef()
	fd := obj.Backing.FD()
	idx, sz := s.index, uint32(s.length)
	client := e.client
	e.mu.Unlock()
	err := rpc(client, idx, sz, fd)
	obj.DecRef(context.Background())
	e.mu.Lock()
	if err != nil {
		return err
	}
	*registered = true
	return nil
}

func (e *encoderFD) registerOutputSlotLocked(s *encOutputSlot) error {
	return e.registerSlotLocked(&s.queueSlot, &s.registered, (*codecClient).registerEncOutputSlot)
}

func (e *encoderFD) registerCaptureSlotLocked(s *encCaptureSlot) error {
	return e.registerSlotLocked(&s.queueSlot, &s.registered, (*codecClient).registerEncCaptureSlot)
}

func (e *encoderFD) ensureEncoderLocked() error {
	return e.ensureSessionLocked(func() (func(*codecClient) error, error) {
		c, ok := e.findEncCapLocked(e.capFourCC)
		if !ok {
			return nil, linuxerr.EINVAL
		}
		pixfmt, ok := encPixFmtToWire(e.outFourCC)
		if !ok {
			return nil, linuxerr.EINVAL
		}
		fpsNum, fpsDen := e.fpsWireLocked()
		profile, level := e.h264Profile, e.h264Level
		if c.codecID == codecHEVC {
			profile, level = e.hevcProfile, e.hevcLevel
		}
		colorStd, colorXfer, colorRange := v4l2ColorToWire(resolveEncoderColor(e.color, e.outWidth, e.outHeight))
		req := encCreateParams{
			codecID: c.codecID, pixfmt: pixfmt,
			width: e.outWidth, height: e.outHeight,
			strideY: e.outStrideY, strideUV: e.outStrideUV, uvOffset: e.outUVOffset,
			bitrate: e.bitrate, bitrateMode: e.bitrateMode,
			fpsNum: fpsNum, fpsDen: fpsDen, gopSize: e.gopSize,
			profile: profile, level: level, prependSPSPPS: e.prependSPSPPS,
			colorStd: colorStd, colorXfer: colorXfer, colorRange: colorRange,
		}
		return func(client *codecClient) error {
			return client.createEncoder(req)
		}, nil
	})
}

func (e *encoderFD) destroyEncoderLocked() {
	e.destroySessionLocked(func() {
		for _, s := range e.outSlots {
			s.registered = false
		}
		for _, s := range e.capSlots {
			s.registered = false
		}
	}, (*codecClient).destroyEnc)
}
