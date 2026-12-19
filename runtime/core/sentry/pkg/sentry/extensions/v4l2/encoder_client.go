//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

func (c *codecClient) queryEncCaps() ([]encCap, error) {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, videoEncCmdQueryCaps)
	rep, err := c.call(req[:])
	if err != nil {
		return nil, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < videoRespCapsHdrSize || u32At(rep.Data, videoOffOpcode) != videoRespEncCaps {
		return nil, linuxerr.EIO
	}
	count := int(u32At(rep.Data, videoRespCapsOffCount))
	if len(rep.Data) < videoRespCapsHdrSize+count*videoEncCapSize {
		return nil, linuxerr.EIO
	}
	caps := make([]encCap, 0, count)
	for i := range count {
		off := videoRespCapsHdrSize + i*videoEncCapSize
		caps = append(caps, encCap{
			codecID:     u32At(rep.Data, off+videoEncCapOffCodecID),
			maxWidth:    u32At(rep.Data, off+videoEncCapOffMaxWidth),
			maxHeight:   u32At(rep.Data, off+videoEncCapOffMaxHeight),
			minWidth:    u32At(rep.Data, off+videoEncCapOffMinWidth),
			minHeight:   u32At(rep.Data, off+videoEncCapOffMinHeight),
			widthAlign:  u32At(rep.Data, off+videoEncCapOffWidthAlign),
			heightAlign: u32At(rep.Data, off+videoEncCapOffHeightAlign),
			maxBitrate:  u32At(rep.Data, off+videoEncCapOffMaxBitrate),
			maxFPS:      u32At(rep.Data, off+videoEncCapOffMaxFPS),
			flags:       u32At(rep.Data, off+videoEncCapOffFlags),
		})
	}
	return caps, nil
}

type encCreateParams struct {
	codecID       uint32
	pixfmt        uint32
	width         uint32
	height        uint32
	strideY       uint32
	strideUV      uint32
	uvOffset      uint32
	bitrate       uint32
	bitrateMode   uint32
	fpsNum        uint32
	fpsDen        uint32
	gopSize       uint32
	profile       uint32
	level         uint32
	prependSPSPPS uint32
	colorStd      uint32
	colorXfer     uint32
	colorRange    uint32
}

func (c *codecClient) createEncoder(p encCreateParams) error {
	var req [videoEncCreateReqSize]byte
	put32(req[:], videoOffOpcode, videoEncCmdCreate)
	put32(req[:], videoEncCreateOffCodecID, p.codecID)
	put32(req[:], videoEncCreateOffPixfmt, p.pixfmt)
	put32(req[:], videoEncCreateOffWidth, p.width)
	put32(req[:], videoEncCreateOffHeight, p.height)
	put32(req[:], videoEncCreateOffStrideY, p.strideY)
	put32(req[:], videoEncCreateOffStrideUV, p.strideUV)
	put32(req[:], videoEncCreateOffUVOffset, p.uvOffset)
	put32(req[:], videoEncCreateOffBitrate, p.bitrate)
	put32(req[:], videoEncCreateOffBitrateMode, p.bitrateMode)
	put32(req[:], videoEncCreateOffFPSNum, p.fpsNum)
	put32(req[:], videoEncCreateOffFPSDen, p.fpsDen)
	put32(req[:], videoEncCreateOffGOPSize, p.gopSize)
	put32(req[:], videoEncCreateOffProfile, p.profile)
	put32(req[:], videoEncCreateOffLevel, p.level)
	put32(req[:], videoEncCreateOffPrependSPSPPS, p.prependSPSPPS)
	put32(req[:], videoEncCreateOffColorStd, p.colorStd)
	put32(req[:], videoEncCreateOffColorXfer, p.colorXfer)
	put32(req[:], videoEncCreateOffColorRange, p.colorRange)
	return c.callOK(req[:])
}

func (c *codecClient) registerEncSlot(opcode, slotIndex, size uint32, memfd int) error {
	var req [videoEncRegisterSlotReqSize]byte
	put32(req[:], videoOffOpcode, opcode)
	put32(req[:], videoEncRegSlotOffIndex, slotIndex)
	put32(req[:], videoEncRegSlotOffSize, size)
	return c.callOK(req[:], memfd)
}

type encQueueInputParams struct {
	bufIndex         uint32
	inputKind        uint32
	length           uint32
	strideY          uint32
	strideUV         uint32
	uvOffset         uint32
	pixfmt           uint32
	flags            uint32
	ptsUs            int64
	localFrameHandle uint32
	peerChannelID    uint64
	poolID           uint64
	bufID            uint64
	generation       uint64
}

func (c *codecClient) queueEncInput(p encQueueInputParams, fds ...int) error {
	var req [videoEncQueueInputReqSize]byte
	put32(req[:], videoOffOpcode, videoEncCmdQueueInput)
	put32(req[:], videoEncQueueInOffBufIndex, p.bufIndex)
	put32(req[:], videoEncQueueInOffInputKind, p.inputKind)
	put32(req[:], videoEncQueueInOffLength, p.length)
	put32(req[:], videoEncQueueInOffStrideY, p.strideY)
	put32(req[:], videoEncQueueInOffStrideUV, p.strideUV)
	put32(req[:], videoEncQueueInOffUVOffset, p.uvOffset)
	put32(req[:], videoEncQueueInOffPixfmt, p.pixfmt)
	put32(req[:], videoEncQueueInOffFlags, p.flags)
	putI64(req[:], videoEncQueueInOffPtsUs, p.ptsUs)
	put32(req[:], videoEncQueueInOffLocalFrame, p.localFrameHandle)
	put64(req[:], videoEncQueueInOffPeerChannelID, p.peerChannelID)
	put64(req[:], videoEncQueueInOffPoolID, p.poolID)
	put64(req[:], videoEncQueueInOffBufID, p.bufID)
	put64(req[:], videoEncQueueInOffGeneration, p.generation)
	return c.sendRaw(req[:], fds...)
}

func (c *codecClient) queueEncCapture(capIndex uint32) error {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoEncCmdQueueCapture)
	put32(req[:], videoSlotOffIndex, capIndex)
	return c.sendRaw(req[:])
}

func (c *codecClient) setEncParams(mask, bitrate, forceKF, fpsNum, fpsDen uint32) error {
	var req [videoEncSetParamsReqSize]byte
	put32(req[:], videoOffOpcode, videoEncCmdSetParams)
	put32(req[:], videoEncSetParamsOffMask, mask)
	put32(req[:], videoEncSetParamsOffBitrate, bitrate)
	put32(req[:], videoEncSetParamsOffForceKF, forceKF)
	put32(req[:], videoEncSetParamsOffFPSNum, fpsNum)
	put32(req[:], videoEncSetParamsOffFPSDen, fpsDen)
	return c.callOK(req[:])
}

func (c *codecClient) drainEnc() error   { return c.callSimpleOK(videoEncCmdDrain) }
func (c *codecClient) flushEnc() error   { return c.callSimpleOK(videoEncCmdFlush) }
func (c *codecClient) destroyEnc() error { return c.callSimpleOK(videoEncCmdDestroy) }
