//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (e *encoderFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	cmd := args[1].Uint()
	addr := args[2].Pointer()
	switch cmd {
	case vidiocQueryCap:
		return 0, encodeQueryCap(ctx, io, addr, codecDriverName, encoderCardName, encoderBusInfo, v4l2M2MDeviceCaps)
	case vidiocEnumFmt:
		return 0, e.ioctlEnumFmt(ctx, io, addr)
	case vidiocEnumFrameSizes:
		return 0, e.ioctlEnumFrameSizes(ctx, io, addr)
	case vidiocEnumFrameIntervals:
		return 0, e.ioctlEnumFrameIntervals(ctx, io, addr)
	case vidiocGFmt:
		return 0, e.ioctlGFmt(ctx, io, addr)
	case vidiocSFmt:
		return 0, e.ioctlSetOrTryFmt(ctx, io, addr, true)
	case vidiocTryFmt:
		return 0, e.ioctlSetOrTryFmt(ctx, io, addr, false)
	case vidiocGParm:
		return 0, e.ioctlGParm(ctx, io, addr)
	case vidiocSParm:
		return 0, e.ioctlSParm(ctx, io, addr)
	case vidiocReqBufs:
		return 0, e.ioctlReqBufs(ctx, io, addr)
	case vidiocQueryBuf:
		return 0, e.ioctlQueryBuf(ctx, io, addr)
	case vidiocQBuf:
		return 0, e.ioctlQBuf(t, io, addr)
	case vidiocDQBuf:
		return 0, e.ioctlDQBuf(t, io, addr)
	case vidiocStreamOn:
		return 0, e.ioctlStreamOn(ctx, io, addr)
	case vidiocStreamOff:
		return 0, e.ioctlStreamOff(ctx, io, addr)
	case vidiocSubscribeEvent:
		return 0, e.ioctlSubscribeEvent(ctx, io, addr, true)
	case vidiocUnsubscribeEvent:
		return 0, e.ioctlSubscribeEvent(ctx, io, addr, false)
	case vidiocDQEvent:
		return 0, e.events.dqEvent(ctx, io, addr, &e.mu)
	case vidiocEncoderCmd:
		return 0, e.ioctlEncoderCmd(ctx, io, addr, true)
	case vidiocTryEncoderCmd:
		return 0, e.ioctlEncoderCmd(ctx, io, addr, false)
	case vidiocGCtrl:
		return 0, e.ioctlGCtrl(ctx, io, addr)
	case vidiocSCtrl:
		return 0, e.ioctlSCtrl(ctx, io, addr)
	case vidiocGExtCtrls:
		return 0, e.ioctlGExtCtrls(ctx, io, addr)
	case vidiocSExtCtrls:
		return 0, e.ioctlSOrTryExtCtrls(ctx, io, addr, true)
	case vidiocTryExtCtrls:
		return 0, e.ioctlSOrTryExtCtrls(ctx, io, addr, false)
	case vidiocQueryCtrl:
		return 0, e.ioctlQueryCtrl(ctx, io, addr)
	case vidiocQueryExtCtrl:
		return 0, e.ioctlQueryExtCtrl(ctx, io, addr)
	case vidiocQueryMenu:
		return 0, e.ioctlQueryMenu(ctx, io, addr)
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (e *encoderFD) ioctlEnumFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFmtDesc]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		mplane := isMplaneType(bufType)
		var matched uint32
		for _, f := range encInputFormats {
			if f.mplane && !mplane {
				continue
			}
			if matched == idx {
				return writeFmtDesc(ctx, io, addr, buf[:], 0, f.fourcc, f.desc)
			}
			matched++
		}
		return linuxerr.EINVAL
	}
	if isCaptureType(bufType) {
		if int(idx) >= len(e.caps) {
			return linuxerr.EINVAL
		}
		fourcc, desc, ok := codecIDToFourCC(e.caps[idx].codecID)
		if !ok {
			return linuxerr.EINVAL
		}
		return writeFmtDesc(ctx, io, addr, buf[:], v4l2FmtFlagCompressed, fourcc, desc)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) ioctlEnumFrameSizes(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmSizeEnum]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != 0 {
		return linuxerr.EINVAL
	}
	fourcc := hostdev.U32At(buf[:], 4)
	e.mu.Lock()
	defer e.mu.Unlock()
	var c encCap
	if found, ok := e.findEncCapLocked(fourcc); ok {
		c = found
	} else if _, ok := encPixFmtToWire(fourcc); ok {
		c = e.activeCapLocked()
	} else {
		return linuxerr.EINVAL
	}
	alignW := max(c.widthAlign, 2)
	alignH := max(c.heightAlign, 2)
	minW := uint32(hostdev.AlignUp(uint64(max(c.minWidth, 16)), uint64(alignW)))
	minH := uint32(hostdev.AlignUp(uint64(max(c.minHeight, 16)), uint64(alignH)))
	maxW := max(alignDown(min(c.maxWidth, maxVideoWidth), alignW), minW)
	maxH := max(alignDown(min(c.maxHeight, maxVideoHeight), alignH), minH)
	return writeStepwiseFrmSize(ctx, io, addr, buf[:], minW, maxW, alignW, minH, maxH, alignH)
}

func (e *encoderFD) ioctlEnumFrameIntervals(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmIvalEnum]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	fourcc := hostdev.U32At(buf[:], 4)
	e.mu.Lock()
	c, ok := e.findEncCapLocked(fourcc)
	if !ok {
		if _, rawOK := encPixFmtToWire(fourcc); !rawOK {
			e.mu.Unlock()
			return linuxerr.EINVAL
		}
		c = e.activeCapLocked()
	}
	e.mu.Unlock()
	maxFPS := c.maxFPS
	if maxFPS == 0 {
		maxFPS = 60
	}
	return writeDiscreteFrmIval(ctx, io, addr, buf[:], idx, maxFPS)
}

func (e *encoderFD) ioctlGFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFormat]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	e.mu.Lock()
	defer e.mu.Unlock()
	switch {
	case isOutputType(bufType):
		fourcc := e.outFourCC
		if !isMplaneType(bufType) && fourcc == pixFmtNV12M {
			fourcc = pixFmtNV12
		}
		encodePixFmt(buf[:], bufType, e.outWidth, e.outHeight, fourcc, e.outStrideY, e.outSizeImage, e.color)
	case isCaptureType(bufType):
		encodePixFmt(buf[:], bufType, e.capWidth, e.capHeight, e.capFourCC, 0, e.capSizeImage, e.color)
	default:
		return linuxerr.EINVAL
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (e *encoderFD) ioctlSetOrTryFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr, commit bool) error {
	var buf [sizeFormat]byte
	bufType, reqW, reqH, reqFourCC, reqSize, err := readFormatRequest(ctx, io, addr, buf[:])
	if err != nil {
		return err
	}
	reqColor := readFormatColor(buf[:], bufType)

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		return e.setOrTryOutputFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, reqColor, commit)
	}
	if isCaptureType(bufType) {
		return e.setOrTryCaptureFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, reqSize, commit)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) setOrTryOutputFmtLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, reqW, reqH, reqFourCC uint32, reqColor v4l2Color, commit bool,
) error {
	if commit && e.streamingOutput {
		return linuxerr.EBUSY
	}
	fourcc := reqFourCC
	if _, ok := encPixFmtToWire(fourcc); !ok {
		fourcc = pixFmtNV12
	}
	if !isMplaneType(bufType) && fourcc == pixFmtNV12M {
		fourcc = pixFmtNV12
	}
	c := e.activeCapLocked()
	w, h := clampAlignDims(reqW, reqH, c.minWidth, c.maxWidth, c.widthAlign, c.minHeight, c.maxHeight, c.heightAlign)
	sz, ok := calcFrameSizeChecked(fourcc, w, h)
	if !ok {
		return linuxerr.EINVAL
	}
	bpl := defaultBytesPerLine(fourcc, w)
	color := resolveEncoderColor(reqColor, w, h)
	if !commit && (reqW == 0 || reqH == 0) {
		// Preserve unspecified colorspace on dimension-less VIDIOC_TRY_FMT probes (e.g. FFmpeg
		// v4l2_try_raw_format) so probing does not stamp 1080p REC709 before S_FMT sets SD dims.
		color = reqColor
	}
	if commit {
		if e.sessionCreated && !e.streamingOutput && !e.streamingCap {
			e.destroyEncoderLocked()
		}
		e.outFourCC = fourcc
		e.outWidth, e.outHeight = w, h
		e.outStrideY = bpl
		e.outStrideUV = ((w + 1) / 2) * 2
		e.outUVOffset = bpl * h
		e.outSizeImage = sz
		e.color = color
		if !e.streamingCap {
			e.capWidth, e.capHeight = w, h
		}
	}
	encodePixFmt(buf, bufType, w, h, fourcc, bpl, sz, color)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func (e *encoderFD) setOrTryCaptureFmtLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, reqW, reqH, reqFourCC, reqSize uint32, commit bool,
) error {
	if commit && e.streamingCap {
		return linuxerr.EBUSY
	}
	c, ok := e.findEncCapLocked(reqFourCC)
	if !ok {
		c = e.caps[0]
		if fcc, _, fOK := codecIDToFourCC(c.codecID); fOK {
			reqFourCC = fcc
		}
	}
	w, h := clampAlignDims(reqW, reqH, c.minWidth, c.maxWidth, c.widthAlign, c.minHeight, c.maxHeight, c.heightAlign)
	sz := min(max(reqSize, defaultOutBufSz), maxOutBufSz)
	if commit {
		if e.sessionCreated && !e.streamingOutput && !e.streamingCap {
			e.destroyEncoderLocked()
		}
		e.capFourCC = reqFourCC
		e.capWidth, e.capHeight, e.capSizeImage = w, h, sz
	}
	encodePixFmt(buf, bufType, w, h, reqFourCC, 0, sz, e.color)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func (e *encoderFD) ioctlGParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	if !isOutputType(bufType) && !isCaptureType(bufType) {
		return linuxerr.EINVAL
	}
	e.mu.Lock()
	num, den := e.tpfNum, e.tpfDen
	e.mu.Unlock()
	encodeStreamParm(buf[:], bufType, num, den)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (e *encoderFD) ioctlSParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	if !isOutputType(bufType) && !isCaptureType(bufType) {
		return linuxerr.EINVAL
	}
	reqNum := hostdev.U32At(buf[:], 12)
	reqDen := hostdev.U32At(buf[:], 16)
	if reqNum == 0 || reqDen == 0 {
		reqNum, reqDen = 1, 30
	}
	e.mu.Lock()
	if maxFPS := e.activeCapLocked().maxFPS; maxFPS > 0 && uint64(reqDen) > uint64(reqNum)*uint64(maxFPS) {
		reqNum, reqDen = 1, maxFPS
	}
	e.tpfNum, e.tpfDen = reqNum, reqDen
	fpsNum, fpsDen := e.fpsWireLocked()
	shouldSend := e.sessionCreated && e.client != nil
	client := e.client
	e.mu.Unlock()
	if shouldSend {
		if err := client.setEncParams(encParamFPS, 0, 0, fpsNum, fpsDen); err != nil {
			return err
		}
	}
	encodeStreamParm(buf[:], bufType, reqNum, reqDen)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (e *encoderFD) ioctlEncoderCmd(ctx context.Context, io usermem.IO, addr hostarch.Addr, exec bool) error {
	return e.ioctlCodecCmd(ctx, io, addr, sizeEncoderCmd, exec, true, (*codecClient).drainEnc, (*codecClient).flushEnc)
}
