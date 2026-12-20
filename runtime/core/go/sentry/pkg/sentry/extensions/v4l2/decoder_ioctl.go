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

func (v *videoFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	cmd := args[1].Uint()
	addr := args[2].Pointer()
	switch cmd {
	case vidiocQueryCap:
		return 0, encodeQueryCap(ctx, io, addr, codecDriverName, decoderCardName, decoderBusInfo, v4l2M2MDeviceCaps)
	case vidiocEnumFmt:
		return 0, v.ioctlEnumFmt(ctx, io, addr)
	case vidiocEnumFrameSizes:
		return 0, v.ioctlEnumFrameSizes(ctx, io, addr)
	case vidiocGFmt:
		return 0, v.ioctlGFmt(ctx, io, addr)
	case vidiocSFmt:
		return 0, v.ioctlSetOrTryFmt(ctx, io, addr, true)
	case vidiocTryFmt:
		return 0, v.ioctlSetOrTryFmt(ctx, io, addr, false)
	case vidiocGSelection, vidiocSSelection:
		return 0, v.ioctlGSelection(ctx, io, addr)
	case vidiocReqBufs:
		return 0, v.ioctlReqBufs(ctx, io, addr)
	case vidiocQueryBuf:
		return 0, v.ioctlQueryBuf(ctx, io, addr)
	case vidiocQBuf:
		return 0, v.ioctlQBuf(ctx, io, addr)
	case vidiocDQBuf:
		return 0, v.ioctlDQBuf(t, io, addr)
	case vidiocStreamOn:
		return 0, v.ioctlStreamOn(ctx, io, addr)
	case vidiocStreamOff:
		return 0, v.ioctlStreamOff(ctx, io, addr)
	case vidiocExpBuf:
		return 0, v.ioctlExpBuf(t, io, addr)
	case vidiocSubscribeEvent:
		return 0, v.ioctlSubscribeEvent(ctx, io, addr, true)
	case vidiocUnsubscribeEvent:
		return 0, v.ioctlSubscribeEvent(ctx, io, addr, false)
	case vidiocDQEvent:
		return 0, v.events.dqEvent(ctx, io, addr, &v.mu)
	case vidiocDecoderCmd:
		return 0, v.ioctlDecoderCmd(ctx, io, addr, true)
	case vidiocTryDecoderCmd:
		return 0, v.ioctlDecoderCmd(ctx, io, addr, false)
	case vidiocGCtrl:
		return 0, v.ioctlGCtrl(ctx, io, addr)
	case vidiocQueryCtrl:
		return 0, v.ioctlQueryCtrl(ctx, io, addr)
	case vidiocGExtCtrls:
		return 0, v.ioctlGExtCtrls(ctx, io, addr)
	case vidiocGParm, vidiocSParm:
		return 0, ioctlDecoderStreamParm(ctx, io, addr)
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (v *videoFD) ioctlEnumFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFmtDesc]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	bufType := hostdev.U32At(buf[:], 4)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if int(idx) >= len(v.caps) {
			return linuxerr.EINVAL
		}
		fourcc, desc, ok := codecIDToFourCC(v.caps[idx].codecID)
		if !ok {
			return linuxerr.EINVAL
		}
		clear(buf[8:])
		hostdev.Put32(buf[:], 8, v4l2FmtFlagCompressed|v4l2FmtFlagDynRes)
		copy(buf[12:44], desc)
		hostdev.Put32(buf[:], 44, fourcc)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	}
	if isCaptureType(bufType) {
		var fourcc uint32
		var desc string
		switch idx {
		case 0:
			fourcc, desc = pixFmtNV12, "Y/UV 4:2:0"
		case 1:
			if !v.supportsP010() {
				return linuxerr.EINVAL
			}
			fourcc, desc = pixFmtP010, "10-bit Y/UV 4:2:0"
		default:
			return linuxerr.EINVAL
		}
		clear(buf[8:])
		copy(buf[12:44], desc)
		hostdev.Put32(buf[:], 44, fourcc)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlEnumFrameSizes(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmSizeEnum]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != 0 {
		return linuxerr.EINVAL
	}
	fourcc := hostdev.U32At(buf[:], 4)
	v.mu.Lock()
	defer v.mu.Unlock()
	var maxW, maxH uint32
	if codec, ok := v.findCodecCap(fourcc); ok {
		maxW, maxH = codec.maxWidth, codec.maxHeight
	} else if fourcc == pixFmtNV12 || (fourcc == pixFmtP010 && v.supportsP010()) {
		for _, c := range v.caps {
			maxW = max(maxW, c.maxWidth)
			maxH = max(maxH, c.maxHeight)
		}
	} else {
		return linuxerr.EINVAL
	}
	if maxW < 16 {
		maxW = 3840
	}
	if maxH < 16 {
		maxH = 2160
	}
	hostdev.Put32(buf[:], 8, v4l2FrmSizeTypeStepwise)
	hostdev.Put32(buf[:], offFrmSizeU+0, 16)
	hostdev.Put32(buf[:], offFrmSizeU+4, maxW)
	hostdev.Put32(buf[:], offFrmSizeU+8, 2)
	hostdev.Put32(buf[:], offFrmSizeU+12, 16)
	hostdev.Put32(buf[:], offFrmSizeU+16, maxH)
	hostdev.Put32(buf[:], offFrmSizeU+20, 2)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (v *videoFD) ioctlGFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFormat]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	v.mu.Lock()
	defer v.mu.Unlock()
	switch {
	case isOutputType(bufType):
		encodePixFmt(buf[:], bufType, v.outWidth, v.outHeight, v.outFourCC, 0, v.outSizeImage, v.color)
	case isCaptureType(bufType):
		encodePixFmt(buf[:], bufType, v.capWidth, v.capHeight, v.capFourCC, v.capStrideY, v.capSizeImage, v.color)
	default:
		return linuxerr.EINVAL
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (v *videoFD) ioctlSetOrTryFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr, commit bool) error {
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

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		return v.setOrTryOutputFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, reqSize, commit)
	}
	if isCaptureType(bufType) {
		return v.setOrTryCaptureFmtLocked(ctx, io, addr, buf[:], bufType, reqW, reqH, reqFourCC, commit)
	}
	return linuxerr.EINVAL
}

func (v *videoFD) setOrTryOutputFmtLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, reqW, reqH, reqFourCC, reqSize uint32, commit bool,
) error {
	if commit && v.streamingOutput {
		return linuxerr.EBUSY
	}
	codec, ok := v.findCodecCap(reqFourCC)
	if !ok {
		codec = v.caps[0]
		if fourcc, _, fOK := codecIDToFourCC(codec.codecID); fOK {
			reqFourCC = fourcc
		}
	}
	w, h := clampDims(reqW, reqH, codec.maxWidth, codec.maxHeight)
	sz := min(max(reqSize, defaultOutBufSz), maxOutBufSz)
	if commit {
		if v.decoderCreated && !v.streamingOutput && !v.streamingCap {
			v.destroyDecoderLocked()
		}
		v.outFourCC = reqFourCC
		v.outWidth, v.outHeight, v.outSizeImage = w, h, sz
		if !v.streamingCap {
			v.capWidth, v.capHeight = w, h
			v.capStrideY = w
			v.capSizeImage = calcFrameSize(v.capFourCC, w, h)
			v.cropLeft, v.cropTop, v.cropWidth, v.cropHeight = 0, 0, w, h
		}
	}
	encodePixFmt(buf, bufType, w, h, reqFourCC, 0, sz, v.color)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func (v *videoFD) setOrTryCaptureFmtLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, reqW, reqH, reqFourCC uint32, commit bool,
) error {
	if commit && v.streamingCap {
		return linuxerr.EBUSY
	}
	fourcc := uint32(pixFmtNV12)
	if reqFourCC == pixFmtP010 && v.supportsP010() {
		fourcc = pixFmtP010
	}
	var maxW, maxH uint32
	for _, c := range v.caps {
		maxW = max(maxW, c.maxWidth)
		maxH = max(maxH, c.maxHeight)
	}
	w, h := v.capWidth, v.capHeight
	if reqW >= 16 && reqH >= 16 {
		w, h = clampDims(reqW, reqH, maxW, maxH)
	} else {
		w, h = clampDims(w, h, maxW, maxH)
	}
	stride := w
	sz, ok := calcFrameSizeChecked(fourcc, stride, h)
	if !ok {
		return linuxerr.EINVAL
	}
	if commit {
		v.capFourCC = fourcc
		v.capWidth, v.capHeight, v.capStrideY, v.capSizeImage = w, h, stride, sz
		v.cropLeft, v.cropTop, v.cropWidth, v.cropHeight = 0, 0, w, h
	}
	encodePixFmt(buf, bufType, w, h, fourcc, stride, sz, v.color)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func (v *videoFD) ioctlGSelection(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSelection]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if !isCaptureType(hostdev.U32At(buf[:], 0)) {
		return linuxerr.EINVAL
	}
	target := hostdev.U32At(buf[:], 4)
	v.mu.Lock()
	defer v.mu.Unlock()
	switch target {
	case v4l2SelTgtCompose, v4l2SelTgtComposeDefault, v4l2SelTgtCrop, v4l2SelTgtCropDefault:
		hostdev.Put32(buf[:], offSelectionRect+0, v.cropLeft)
		hostdev.Put32(buf[:], offSelectionRect+4, v.cropTop)
		hostdev.Put32(buf[:], offSelectionRect+8, v.cropWidth)
		hostdev.Put32(buf[:], offSelectionRect+12, v.cropHeight)
	case v4l2SelTgtComposeBounds, v4l2SelTgtComposePadded, v4l2SelTgtCropBounds:
		hostdev.Put32(buf[:], offSelectionRect+0, 0)
		hostdev.Put32(buf[:], offSelectionRect+4, 0)
		hostdev.Put32(buf[:], offSelectionRect+8, v.capWidth)
		hostdev.Put32(buf[:], offSelectionRect+12, v.capHeight)
	default:
		return linuxerr.EINVAL
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (v *videoFD) ioctlSubscribeEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr, sub bool) error {
	var buf [sizeEventSubscription]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	v.mu.Lock()
	defer v.mu.Unlock()
	return v.events.subscribe(hostdev.U32At(buf[:], 0), sub, true)
}

func (v *videoFD) ioctlDecoderCmd(ctx context.Context, io usermem.IO, addr hostarch.Addr, exec bool) error {
	var buf [sizeDecoderCmd]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	switch hostdev.U32At(buf[:], 0) {
	case v4l2DecCmdStop:
		if !exec {
			return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
		}
		v.mu.Lock()
		if !v.decoderCreated {
			v.eosReached = true
			v.mu.Unlock()
			v.wq.Notify(waiter.ReadableEvents)
			return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
		}
		v.draining = true
		client := v.client
		v.mu.Unlock()
		if client != nil {
			if err := client.drain(); err != nil {
				return err
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	case v4l2DecCmdStart:
		if exec {
			v.mu.Lock()
			needFlush := (v.draining || v.eosReached) && v.decoderCreated && v.client != nil
			client := v.client
			v.draining = false
			v.eosReached = false
			v.lastBufSent = false
			v.mu.Unlock()
			if needFlush {
				if err := client.flush(); err != nil {
					return err
				}
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	default:
		return linuxerr.EINVAL
	}
}

func (v *videoFD) ioctlGCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeControl]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	v.mu.Lock()
	val := v.minCaptureBufs
	v.mu.Unlock()
	hostdev.Put32(buf[:], 4, val)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (v *videoFD) ioctlQueryCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeQueryCtrl]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	v.mu.Lock()
	val := v.minCaptureBufs
	v.mu.Unlock()
	clear(buf[4:])
	hostdev.Put32(buf[:], 4, v4l2CtrlTypeInteger)
	copy(buf[8:40], "Min Number of Capture Buffers")
	hostdev.Put32(buf[:], 40, 1)
	hostdev.Put32(buf[:], 44, maxQueueSlots)
	hostdev.Put32(buf[:], 48, 1)
	hostdev.Put32(buf[:], 52, val)
	hostdev.Put32(buf[:], 56, v4l2CtrlFlagReadOnly)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (v *videoFD) ioctlGExtCtrls(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var hdr [sizeExtControls]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, hdr[:], len(hdr)); err != nil {
		return err
	}
	count := hostdev.U32At(hdr[:], 4)
	if count == 0 {
		return nil
	}
	if count > 32 {
		return linuxerr.EINVAL
	}
	ptr := hostarch.Addr(hostdev.U64At(hdr[:], offExtCtrlsPtr))
	v.mu.Lock()
	minCap := v.minCaptureBufs
	v.mu.Unlock()
	for i := range count {
		ctrlAddr := ptr + hostarch.Addr(i*sizeExtControl)
		var ctrl [sizeExtControl]byte
		if err := hostdev.CopyInStruct(ctx, io, ctrlAddr, ctrl[:], len(ctrl)); err != nil {
			return err
		}
		if hostdev.U32At(ctrl[:], 0) != v4l2CIDMinBuffersForCapture {
			return linuxerr.EINVAL
		}
		hostdev.Put32(ctrl[:], offExtCtrlVal, minCap)
		if err := hostdev.CopyOutStruct(ctx, io, ctrlAddr, ctrl[:], len(ctrl)); err != nil {
			return err
		}
	}
	return nil
}

func ioctlDecoderStreamParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	bufType := hostdev.U32At(buf[:], 0)
	if !isOutputType(bufType) && !isCaptureType(bufType) {
		return linuxerr.EINVAL
	}
	encodeStreamParm(buf[:], bufType, 1, 60)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}
