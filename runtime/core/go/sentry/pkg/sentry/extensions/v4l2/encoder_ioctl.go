//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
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
				clear(buf[8:])
				copy(buf[12:44], f.desc)
				hostdev.Put32(buf[:], 44, f.fourcc)
				return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
		clear(buf[8:])
		hostdev.Put32(buf[:], 8, v4l2FmtFlagCompressed)
		copy(buf[12:44], desc)
		hostdev.Put32(buf[:], 44, fourcc)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
	minW := alignUp(max(c.minWidth, 16), alignW)
	minH := alignUp(max(c.minHeight, 16), alignH)
	maxW := max(alignDown(min(c.maxWidth, maxVideoWidth), alignW), minW)
	maxH := max(alignDown(min(c.maxHeight, maxVideoHeight), alignH), minH)
	hostdev.Put32(buf[:], 8, v4l2FrmSizeTypeStepwise)
	hostdev.Put32(buf[:], offFrmSizeU+0, minW)
	hostdev.Put32(buf[:], offFrmSizeU+4, maxW)
	hostdev.Put32(buf[:], offFrmSizeU+8, alignW)
	hostdev.Put32(buf[:], offFrmSizeU+12, minH)
	hostdev.Put32(buf[:], offFrmSizeU+16, maxH)
	hostdev.Put32(buf[:], offFrmSizeU+20, alignH)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
	rates := discreteRatesForMaxFPS(maxFPS)
	if int(idx) >= len(rates) {
		return linuxerr.EINVAL
	}
	hostdev.Put32(buf[:], 16, v4l2FrmIvalTypeDiscrete)
	hostdev.Put32(buf[:], offFrmIvalU+0, 1)
	hostdev.Put32(buf[:], offFrmIvalU+4, rates[idx])
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	reqW := hostdev.U32At(buf[:], offFormatFmt+0)
	reqH := hostdev.U32At(buf[:], offFormatFmt+4)
	reqFourCC := hostdev.U32At(buf[:], offFormatFmt+8)
	var reqSize uint32
	if isMplaneType(bufType) {
		reqSize = hostdev.U32At(buf[:], offFormatFmt+offMplanePlaneFmt)
	} else {
		reqSize = hostdev.U32At(buf[:], offFormatFmt+20)
	}

	e.mu.Lock()
	defer e.mu.Unlock()
	if isOutputType(bufType) {
		return e.setOrTryOutputFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, commit)
	}
	if isCaptureType(bufType) {
		return e.setOrTryCaptureFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, reqSize, commit)
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) setOrTryOutputFmtLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, reqW, reqH, reqFourCC uint32, commit bool,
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
	if commit {
		if e.encoderCreated && !e.streamingOutput && !e.streamingCap {
			e.destroyEncoderLocked()
		}
		e.outFourCC = fourcc
		e.outWidth, e.outHeight = w, h
		e.outStrideY = bpl
		e.outStrideUV = ((w + 1) / 2) * 2
		e.outUVOffset = bpl * h
		e.outSizeImage = sz
		if !e.streamingCap {
			e.capWidth, e.capHeight = w, h
		}
	}
	encodePixFmt(buf, bufType, w, h, fourcc, bpl, sz, e.color)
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
		if e.encoderCreated && !e.streamingOutput && !e.streamingCap {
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
	shouldSend := e.encoderCreated && e.client != nil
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

func (e *encoderFD) ioctlSubscribeEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr, sub bool) error {
	var buf [sizeEventSubscription]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.events.subscribe(hostdev.U32At(buf[:], 0), sub, false)
}

func (e *encoderFD) ioctlEncoderCmd(ctx context.Context, io usermem.IO, addr hostarch.Addr, exec bool) error {
	var buf [sizeEncoderCmd]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	switch hostdev.U32At(buf[:], 0) {
	case v4l2EncCmdStop:
		if !exec {
			return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
		}
		e.mu.Lock()
		if !e.encoderCreated {
			e.eosReached = true
			mask := waiter.ReadableEvents
			if e.events.push(v4l2EventEOS, 0) {
				mask |= waiter.EventPri
			}
			e.mu.Unlock()
			e.wq.Notify(mask)
			return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
		}
		e.draining = true
		client := e.client
		e.mu.Unlock()
		if client != nil {
			if err := client.drainEnc(); err != nil {
				return err
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	case v4l2EncCmdStart:
		if exec {
			e.mu.Lock()
			needFlush := (e.draining || e.eosReached) && e.encoderCreated && e.client != nil
			client := e.client
			e.draining = false
			e.eosReached = false
			e.lastBufSent = false
			e.mu.Unlock()
			if needFlush {
				if err := client.flushEnc(); err != nil {
					return err
				}
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	default:
		return linuxerr.EINVAL
	}
}
