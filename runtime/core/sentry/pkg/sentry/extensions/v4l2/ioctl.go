//go:build linux || android

package v4l2

import (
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
		return 0, ioctlQueryCap(ctx, io, addr)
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
	case vidiocGSelection:
		return 0, v.ioctlGSelection(ctx, io, addr)
	case vidiocSSelection:
		return 0, v.ioctlSSelection(ctx, io, addr)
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
		return 0, v.ioctlDQEvent(ctx, io, addr)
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
		return 0, ioctlStreamParm(ctx, io, addr)
	default:
		return 0, linuxerr.ENOTTY
	}
}

func ioctlQueryCap(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeCapability]byte
	copy(buf[0:16], driverName)
	copy(buf[16:48], cardName)
	copy(buf[48:80], busInfo)
	put32(buf[:], 80, (6<<16)|(6<<8))
	put32(buf[:], 84, v4l2DeviceCaps|v4l2CapDeviceCaps)
	put32(buf[:], 88, v4l2DeviceCaps)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlEnumFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFmtDesc]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	idx := u32At(buf[:], 0)
	bufType := u32At(buf[:], 4)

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
		put32(buf[:], 8, v4l2FmtFlagCompressed|v4l2FmtFlagDynRes)
		copy(buf[12:44], desc)
		put32(buf[:], 44, fourcc)
		return copyOutStruct(ctx, io, addr, buf[:])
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
		put32(buf[:], 44, fourcc)
		return copyOutStruct(ctx, io, addr, buf[:])
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlEnumFrameSizes(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmSizeEnum]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	if u32At(buf[:], 0) != 0 {
		return linuxerr.EINVAL
	}
	fourcc := u32At(buf[:], 4)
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
	put32(buf[:], 8, v4l2FrmSizeTypeStepwise)
	put32(buf[:], offFrmSizeU+0, 16)
	put32(buf[:], offFrmSizeU+4, maxW)
	put32(buf[:], offFrmSizeU+8, 2)
	put32(buf[:], offFrmSizeU+12, 16)
	put32(buf[:], offFrmSizeU+16, maxH)
	put32(buf[:], offFrmSizeU+20, 2)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlGFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFormat]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)
	v.mu.Lock()
	defer v.mu.Unlock()
	if err := v.encodeFormatLocked(buf[:], bufType); err != nil {
		return err
	}
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlSetOrTryFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr, commit bool) error {
	var buf [sizeFormat]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)
	reqW := u32At(buf[:], offFormatFmt+0)
	reqH := u32At(buf[:], offFormatFmt+4)
	reqFourCC := u32At(buf[:], offFormatFmt+8)
	var reqSize uint32
	if isMplaneType(bufType) {
		reqSize = u32At(buf[:], offFormatFmt+offMplanePlaneFmt)
	} else {
		reqSize = u32At(buf[:], offFormatFmt+20)
	}

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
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
		encodePixFmt(buf[:], bufType, w, h, reqFourCC, 0, sz, v.color)
		return copyOutStruct(ctx, io, addr, buf[:])
	}
	if isCaptureType(bufType) {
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
		encodePixFmt(buf[:], bufType, w, h, fourcc, stride, sz, v.color)
		return copyOutStruct(ctx, io, addr, buf[:])
	}
	return linuxerr.EINVAL
}

func (v *videoFD) encodeFormatLocked(buf []byte, bufType uint32) error {
	switch {
	case isOutputType(bufType):
		encodePixFmt(buf, bufType, v.outWidth, v.outHeight, v.outFourCC, 0, v.outSizeImage, v.color)
		return nil
	case isCaptureType(bufType):
		encodePixFmt(buf, bufType, v.capWidth, v.capHeight, v.capFourCC, v.capStrideY, v.capSizeImage, v.color)
		return nil
	default:
		return linuxerr.EINVAL
	}
}

func encodePixFmt(buf []byte, bufType, w, h, fourcc, bpl, sizeImage uint32, c v4l2Color) {
	clear(buf[offFormatFmt:])
	put32(buf, 0, bufType)
	if isMplaneType(bufType) {
		put32(buf, offFormatFmt+0, w)
		put32(buf, offFormatFmt+4, h)
		put32(buf, offFormatFmt+8, fourcc)
		put32(buf, offFormatFmt+12, v4l2FieldNone)
		put32(buf, offFormatFmt+16, c.colorspace)
		put32(buf, offFormatFmt+offMplanePlaneFmt+0, sizeImage)
		put32(buf, offFormatFmt+offMplanePlaneFmt+4, bpl)
		buf[offFormatFmt+offMplaneNumPlanes] = 1
		buf[offFormatFmt+offMplaneYcbcrEnc] = c.ycbcrEnc
		buf[offFormatFmt+offMplaneQuantization] = c.quantization
		buf[offFormatFmt+offMplaneXferFunc] = c.xferFunc
		return
	}
	put32(buf, offFormatFmt+0, w)
	put32(buf, offFormatFmt+4, h)
	put32(buf, offFormatFmt+8, fourcc)
	put32(buf, offFormatFmt+12, v4l2FieldNone)
	put32(buf, offFormatFmt+16, bpl)
	put32(buf, offFormatFmt+20, sizeImage)
	put32(buf, offFormatFmt+24, c.colorspace)
	put32(buf, offFormatFmt+36, uint32(c.ycbcrEnc))
	put32(buf, offFormatFmt+40, uint32(c.quantization))
	put32(buf, offFormatFmt+44, uint32(c.xferFunc))
}

const (
	maxVideoWidth  = 8192
	maxVideoHeight = 8192
)

func clampDims(w, h, maxW, maxH uint32) (uint32, uint32) {
	if maxW < 16 {
		maxW = 3840
	}
	if maxH < 16 {
		maxH = 2160
	}
	maxW = min(maxW, maxVideoWidth)
	maxH = min(maxH, maxVideoHeight)
	if w == 0 {
		w = 1920
	}
	if h == 0 {
		h = 1080
	}
	return alignEven(min(max(w, 16), maxW)), alignEven(min(max(h, 16), maxH))
}

func alignEven(v uint32) uint32 { return (v + 1) &^ 1 }

func (v *videoFD) ioctlGSelection(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSelection]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)
	target := u32At(buf[:], 4)
	if !isCaptureType(bufType) {
		return linuxerr.EINVAL
	}
	v.mu.Lock()
	defer v.mu.Unlock()
	switch target {
	case v4l2SelTgtCompose, v4l2SelTgtComposeDefault, v4l2SelTgtCrop, v4l2SelTgtCropDefault:
		put32(buf[:], offSelectionRect+0, v.cropLeft)
		put32(buf[:], offSelectionRect+4, v.cropTop)
		put32(buf[:], offSelectionRect+8, v.cropWidth)
		put32(buf[:], offSelectionRect+12, v.cropHeight)
	case v4l2SelTgtComposeBounds, v4l2SelTgtComposePadded, v4l2SelTgtCropBounds:
		put32(buf[:], offSelectionRect+0, 0)
		put32(buf[:], offSelectionRect+4, 0)
		put32(buf[:], offSelectionRect+8, v.capWidth)
		put32(buf[:], offSelectionRect+12, v.capHeight)
	default:
		return linuxerr.EINVAL
	}
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlSSelection(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	return v.ioctlGSelection(ctx, io, addr)
}

func (v *videoFD) ioctlSubscribeEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr, sub bool) error {
	var buf [sizeEventSubscription]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	evType := u32At(buf[:], 0)
	v.mu.Lock()
	defer v.mu.Unlock()
	switch evType {
	case v4l2EventSourceChange:
		v.subSourceChange = sub
	case v4l2EventEOS:
		v.subEOS = sub
	case v4l2EventAll:
		if sub {
			return linuxerr.EINVAL
		}
		v.subSourceChange = false
		v.subEOS = false
		v.events = nil
	default:
		return linuxerr.EINVAL
	}
	return nil
}

func (v *videoFD) ioctlDQEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	v.mu.Lock()
	if len(v.events) == 0 {
		v.mu.Unlock()
		return linuxerr.ENOENT
	}
	ev := v.events[0]
	v.events = v.events[1:]
	pending := uint32(len(v.events))
	v.mu.Unlock()

	var buf [sizeEvent]byte
	put32(buf[:], 0, ev.evType)
	if ev.evType == v4l2EventSourceChange {
		put32(buf[:], offEventU, ev.changes)
	}
	put32(buf[:], offEventPending, pending)
	put32(buf[:], offEventSequence, ev.sequence)
	putI64(buf[:], offEventTime, ev.ts.Unix())
	putI64(buf[:], offEventTime+8, int64(ev.ts.Nanosecond()))
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlDecoderCmd(ctx context.Context, io usermem.IO, addr hostarch.Addr, exec bool) error {
	var buf [sizeDecoderCmd]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	cmd := u32At(buf[:], 0)
	switch cmd {
	case v4l2DecCmdStop:
		if !exec {
			return copyOutStruct(ctx, io, addr, buf[:])
		}
		v.mu.Lock()
		if !v.decoderCreated {
			v.eosReached = true
			v.mu.Unlock()
			v.wq.Notify(waiter.ReadableEvents)
			return copyOutStruct(ctx, io, addr, buf[:])
		}
		v.draining = true
		client := v.client
		v.mu.Unlock()
		if client != nil {
			if err := client.drain(); err != nil {
				return err
			}
		}
		return copyOutStruct(ctx, io, addr, buf[:])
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
				_ = client.flush()
			}
		}
		return copyOutStruct(ctx, io, addr, buf[:])
	default:
		return linuxerr.EINVAL
	}
}

func (v *videoFD) ioctlGCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeControl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	if u32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	v.mu.Lock()
	val := v.minCaptureBufs
	v.mu.Unlock()
	put32(buf[:], 4, val)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlQueryCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeQueryCtrl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	if u32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	v.mu.Lock()
	val := v.minCaptureBufs
	v.mu.Unlock()
	clear(buf[4:])
	put32(buf[:], 4, v4l2CtrlTypeInteger)
	copy(buf[8:40], "Min Number of Capture Buffers")
	put32(buf[:], 40, 1)
	put32(buf[:], 44, maxQueueSlots)
	put32(buf[:], 48, 1)
	put32(buf[:], 52, val)
	put32(buf[:], 56, v4l2CtrlFlagReadOnly)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) ioctlGExtCtrls(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var hdr [sizeExtControls]byte
	if err := copyInStruct(ctx, io, addr, hdr[:]); err != nil {
		return err
	}
	count := u32At(hdr[:], 4)
	if count == 0 {
		return nil
	}
	if count > 32 {
		return linuxerr.EINVAL
	}
	ptr := hostarch.Addr(u64At(hdr[:], offExtCtrlsPtr))
	v.mu.Lock()
	minCap := v.minCaptureBufs
	v.mu.Unlock()
	for i := range count {
		ctrlAddr := ptr + hostarch.Addr(i*sizeExtControl)
		var ctrl [sizeExtControl]byte
		if err := copyInStruct(ctx, io, ctrlAddr, ctrl[:]); err != nil {
			return err
		}
		if u32At(ctrl[:], 0) != v4l2CIDMinBuffersForCapture {
			return linuxerr.EINVAL
		}
		put32(ctrl[:], offExtCtrlVal, minCap)
		if err := copyOutStruct(ctx, io, ctrlAddr, ctrl[:]); err != nil {
			return err
		}
	}
	return nil
}

func ioctlStreamParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)
	if !isOutputType(bufType) && !isCaptureType(bufType) {
		return linuxerr.EINVAL
	}
	// timeperframe numerator=1, denominator=60 at parm.output/capture offset 12..20.
	put32(buf[:], 12, 1)
	put32(buf[:], 16, 60)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (v *videoFD) destroyDecoderLocked() {
	for v.creatingDecoder {
		done := v.createDone
		v.mu.Unlock()
		<-done
		v.mu.Lock()
	}
	if !v.decoderCreated || v.client == nil {
		return
	}
	client := v.client
	v.decoderCreated = false
	v.mu.Unlock()
	_ = client.destroy()
	v.mu.Lock()
}
