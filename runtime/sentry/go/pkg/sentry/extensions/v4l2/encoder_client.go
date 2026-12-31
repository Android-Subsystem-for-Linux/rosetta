//go:build linux || android

package v4l2

import (
	stdcontext "context"

	"github.com/godbus/dbus/v5"
)

func (c *codecClient) queryEncCaps(ctx stdcontext.Context) ([]encCap, error) {
	raw, err := c.proxy.EncQueryCaps(ctx)
	if err != nil {
		return nil, dbusIOErr(err)
	}
	caps := make([]encCap, 0, len(raw))
	for _, r := range raw {
		caps = append(caps, encCap{
			codecID:     r.V0,
			maxWidth:    r.V1,
			maxHeight:   r.V2,
			minWidth:    r.V3,
			minHeight:   r.V4,
			widthAlign:  r.V5,
			heightAlign: r.V6,
			maxBitrate:  r.V7,
			maxFPS:      r.V8,
			flags:       r.V9,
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
	geom := struct {
		V0 uint32
		V1 uint32
		V2 uint32
		V3 uint32
		V4 uint32
	}{p.width, p.height, p.strideY, p.strideUV, p.uvOffset}
	rateCtrl := struct {
		V0 uint32
		V1 uint32
		V2 uint32
		V3 uint32
		V4 uint32
		V5 uint32
		V6 uint32
		V7 uint32
	}{p.bitrate, p.bitrateMode, p.fpsNum, p.fpsDen, p.gopSize, p.profile, p.level, p.prependSPSPPS}
	color := struct {
		V0 uint32
		V1 uint32
		V2 uint32
	}{p.colorStd, p.colorXfer, p.colorRange}

	return dbusIOErr(c.proxy.EncCreate(stdcontext.Background(), p.codecID, p.pixfmt, geom, rateCtrl, color))
}

func (c *codecClient) registerEncOutputSlot(slotIndex, size uint32, memfd int) error {
	return dbusIOErr(c.proxy.EncRegisterOutputSlot(stdcontext.Background(), slotIndex, size, dbus.UnixFD(memfd)))
}

func (c *codecClient) registerEncCaptureSlot(slotIndex, size uint32, memfd int) error {
	return dbusIOErr(c.proxy.EncRegisterCaptureSlot(stdcontext.Background(), slotIndex, size, dbus.UnixFD(memfd)))
}

type encQueueInputParams struct {
	bufIndex         uint32
	inputKind        uint32
	length           uint32
	dataOffset       uint32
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
	dbusFDs := make([]dbus.UnixFD, 0, len(fds))
	for _, fd := range fds {
		dbusFDs = append(dbusFDs, dbus.UnixFD(fd))
	}
	return dbusIOErr(c.proxy.EncQueueInput(
		stdcontext.Background(),
		p.bufIndex,
		p.inputKind,
		p.length,
		p.strideY,
		p.strideUV,
		p.uvOffset,
		p.pixfmt,
		p.flags,
		p.ptsUs,
		p.localFrameHandle,
		p.peerChannelID,
		p.poolID,
		p.bufID,
		p.generation,
		p.dataOffset,
		dbusFDs,
	))
}

func (c *codecClient) queueEncCapture(capIndex uint32) error {
	return dbusIOErr(c.proxy.EncQueueCapture(stdcontext.Background(), capIndex))
}

func (c *codecClient) setEncParams(mask, bitrate, forceKF, fpsNum, fpsDen uint32) error {
	return dbusIOErr(c.proxy.EncSetParams(stdcontext.Background(), mask, bitrate, forceKF, fpsNum, fpsDen))
}

func (c *codecClient) drainEnc() error {
	return dbusIOErr(c.proxy.EncDrain(stdcontext.Background()))
}

func (c *codecClient) flushEnc() error {
	return dbusIOErr(c.proxy.EncFlush(stdcontext.Background()))
}

func (c *codecClient) destroyEnc() error {
	return dbusIOErr(c.proxy.EncDestroy(stdcontext.Background()))
}
