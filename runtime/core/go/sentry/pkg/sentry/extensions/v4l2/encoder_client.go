//go:build linux || android

package v4l2

import (
	stdcontext "context"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

func (c *codecClient) queryEncCaps(ctx stdcontext.Context) ([]encCap, error) {
	raw, err := c.proxy.EncQueryCaps(ctx)
	if err != nil {
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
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

	if err := c.proxy.EncCreate(stdcontext.Background(), p.codecID, p.pixfmt, geom, rateCtrl, color); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) registerEncOutputSlot(slotIndex, size uint32, memfd int) error {
	if err := c.proxy.EncRegisterOutputSlot(stdcontext.Background(), slotIndex, size, dbus.UnixFD(memfd)); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) registerEncCaptureSlot(slotIndex, size uint32, memfd int) error {
	if err := c.proxy.EncRegisterCaptureSlot(stdcontext.Background(), slotIndex, size, dbus.UnixFD(memfd)); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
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
	dbusFDs := make([]dbus.UnixFD, 0, len(fds))
	for _, fd := range fds {
		dbusFDs = append(dbusFDs, dbus.UnixFD(fd))
	}
	if err := c.proxy.EncQueueInput(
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
		dbusFDs,
	); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) queueEncCapture(capIndex uint32) error {
	if err := c.proxy.EncQueueCapture(stdcontext.Background(), capIndex); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) setEncParams(mask, bitrate, forceKF, fpsNum, fpsDen uint32) error {
	if err := c.proxy.EncSetParams(stdcontext.Background(), mask, bitrate, forceKF, fpsNum, fpsDen); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) drainEnc() error {
	if err := c.proxy.EncDrain(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) flushEnc() error {
	if err := c.proxy.EncFlush(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) destroyEnc() error {
	if err := c.proxy.EncDestroy(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}
