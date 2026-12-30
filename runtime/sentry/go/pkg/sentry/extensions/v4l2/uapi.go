//go:build linux || android

// Package v4l2 implements Linux V4L2 video decoder (/dev/video32), hardware
// video encoder (/dev/video33), and camera capture (/dev/video0..N) devices
// in gVisor Sentry, bridging standard V4L2 ioctls and zero-copy DMA-BUF
// sharing to the host CodecService and CameraService.
package v4l2

import "math"

const (
	// Linux V4L2 character device numbering (major 81).
	CharMajor       = 81
	CameraMinorBase = 0
	DecoderMinor    = 32
	EncoderMinor    = 33

	// Linux ARM64 V4L2 ioctl command numbers (verified against Linux UAPI videodev2.h).
	vidiocQueryCap           = 0x80685600
	vidiocEnumFmt            = 0xc0405602
	vidiocGFmt               = 0xc0d05604
	vidiocSFmt               = 0xc0d05605
	vidiocReqBufs            = 0xc0145608
	vidiocQueryBuf           = 0xc0585609
	vidiocQBuf               = 0xc058560f
	vidiocExpBuf             = 0xc0405610
	vidiocDQBuf              = 0xc0585611
	vidiocStreamOn           = 0x40045612
	vidiocStreamOff          = 0x40045613
	vidiocGParm              = 0xc0cc5615
	vidiocSParm              = 0xc0cc5616
	vidiocEnumInput          = 0xc050561a
	vidiocGCtrl              = 0xc008561b
	vidiocSCtrl              = 0xc008561c
	vidiocQueryCtrl          = 0xc0445624
	vidiocQueryMenu          = 0xc02c5625
	vidiocGInput             = 0x80045626
	vidiocSInput             = 0xc0045627
	vidiocCropCap            = 0xc02c563a
	vidiocTryFmt             = 0xc0d05640
	vidiocGExtCtrls          = 0xc0205647
	vidiocSExtCtrls          = 0xc0205648
	vidiocTryExtCtrls        = 0xc0205649
	vidiocEnumFrameSizes     = 0xc02c564a
	vidiocEnumFrameIntervals = 0xc034564b
	vidiocEncoderCmd         = 0xc028564d
	vidiocTryEncoderCmd      = 0xc028564e
	vidiocDQEvent            = 0x80885659
	vidiocSubscribeEvent     = 0x4020565a
	vidiocUnsubscribeEvent   = 0x4020565b
	vidiocGSelection         = 0xc040565e
	vidiocSSelection         = 0xc040565f
	vidiocDecoderCmd         = 0xc0485660
	vidiocTryDecoderCmd      = 0xc0485661
	vidiocQueryExtCtrl       = 0xc0e85667

	// Linux ARM64 V4L2 struct sizes.
	sizeCapability        = 104
	sizeFmtDesc           = 64
	sizeFormat            = 208
	sizeRequestBuffers    = 20
	sizeBuffer            = 88
	sizePlane             = 64
	sizeExportBuffer      = 64
	sizeSelection         = 64
	sizeInput             = 80
	sizeCropCap           = 44
	sizeEvent             = 136
	sizeEventSubscription = 32
	sizeEncoderCmd        = 40
	sizeDecoderCmd        = 72
	sizeFrmSizeEnum       = 44
	sizeFrmIvalEnum       = 52
	sizeControl           = 8
	sizeQueryCtrl         = 68
	sizeQueryExtCtrl      = 232
	sizeQueryMenu         = 44
	sizeExtControls       = 32
	sizeExtControl        = 20
	sizeStreamParm        = 204

	// Field offsets inside Linux ARM64 V4L2 structs.
	offFormatFmt          = 8
	offMplanePlaneFmt     = 20
	offMplaneNumPlanes    = 180
	offMplaneYcbcrEnc     = 182
	offMplaneQuantization = 183
	offMplaneXferFunc     = 184
	sizePlanePixFormat    = 20

	offBufBytesUsed  = 8
	offBufFlags      = 12
	offBufField      = 16
	offBufTimestamp  = 24
	offBufSequence   = 56
	offBufMemory     = 60
	offBufM          = 64
	offBufLength     = 72
	offPlaneM        = 8
	offPlaneDataOff  = 16
	offSelectionRect = 12
	offEventU        = 8
	offEventPending  = 72
	offEventSequence = 76
	offEventTime     = 80
	offFrmSizeU      = 12
	offFrmIvalU      = 20
	offExtCtrlsErr   = 8
	offExtCtrlsPtr   = 24
	offExtCtrlVal    = 12

	// V4L2 capabilities.
	v4l2CapVideoCapture   = 0x00000001
	v4l2CapVideoM2MMplane = 0x00004000
	v4l2CapVideoM2M       = 0x00008000
	v4l2CapStreaming      = 0x04000000
	v4l2CapDeviceCaps     = 0x80000000
	v4l2M2MDeviceCaps     = v4l2CapVideoM2MMplane | v4l2CapVideoM2M | v4l2CapStreaming
	v4l2CameraDeviceCaps  = v4l2CapVideoCapture | v4l2CapStreaming
	v4l2CapTimePerFrame   = 0x1000
	v4l2InputTypeCamera   = 2

	// V4L2 buffer types.
	v4l2BufTypeVideoCapture       = 1
	v4l2BufTypeVideoOutput        = 2
	v4l2BufTypeVideoCaptureMplane = 9
	v4l2BufTypeVideoOutputMplane  = 10

	// V4L2 memory, field, format, and frame enumeration flags.
	v4l2MemoryMmap           = 1
	v4l2MemoryDmaBuf         = 4
	v4l2BufCapSupportsMmap   = 1 << 0
	v4l2BufCapSupportsDmaBuf = 1 << 2
	v4l2FieldNone            = 1
	v4l2FmtFlagCompressed    = 1 << 0
	v4l2FmtFlagDynRes        = 1 << 3
	v4l2FrmSizeTypeDiscrete  = 1
	v4l2FrmSizeTypeStepwise  = 3
	v4l2FrmIvalTypeDiscrete  = 1
	v4l2KernelVersion        = (6 << 16) | (6 << 8)

	// V4L2 buffer flags.
	v4l2BufFlagMapped             = 0x00000001
	v4l2BufFlagQueued             = 0x00000002
	v4l2BufFlagDone               = 0x00000004
	v4l2BufFlagKeyframe           = 0x00000008
	v4l2BufFlagError              = 0x00000040
	v4l2BufFlagTimestampMonotonic = 0x00002000
	v4l2BufFlagTimestampCopy      = 0x00004000
	v4l2BufFlagLast               = 0x00100000

	// V4L2 events.
	v4l2EventAll             = 0
	v4l2EventEOS             = 2
	v4l2EventSourceChange    = 5
	v4l2EventSrcChResolution = 1 << 0

	// V4L2 decoder / encoder commands (START=0, STOP=1 for both).
	v4l2CodecCmdStart = 0
	v4l2CodecCmdStop  = 1

	// V4L2 selection targets.
	v4l2SelTgtCrop           = 0x0000
	v4l2SelTgtCropDefault    = 0x0001
	v4l2SelTgtCropBounds     = 0x0002
	v4l2SelTgtCompose        = 0x0100
	v4l2SelTgtComposeDefault = 0x0101
	v4l2SelTgtComposeBounds  = 0x0102
	v4l2SelTgtComposePadded  = 0x0103

	// V4L2 control IDs (verified against Linux UAPI v4l2-controls.h).
	v4l2CIDBase                   = 0x00980900
	v4l2CIDMinBuffersForCapture   = v4l2CIDBase + 39
	v4l2CIDMinBuffersForOutput    = v4l2CIDBase + 40
	v4l2CIDCodecBase              = 0x00990900
	v4l2CIDMpegVideoBFrames       = v4l2CIDCodecBase + 202
	v4l2CIDMpegVideoGOPSize       = v4l2CIDCodecBase + 203
	v4l2CIDMpegVideoBitrateMode   = v4l2CIDCodecBase + 206
	v4l2CIDMpegVideoBitrate       = v4l2CIDCodecBase + 207
	v4l2CIDMpegVideoHeaderMode    = v4l2CIDCodecBase + 216
	v4l2CIDMpegVideoForceKeyFrame = v4l2CIDCodecBase + 229
	v4l2CIDMpegVideoH264Level     = v4l2CIDCodecBase + 359
	v4l2CIDMpegVideoH264Profile   = v4l2CIDCodecBase + 363
	v4l2CIDMpegVideoHEVCProfile   = v4l2CIDCodecBase + 615
	v4l2CIDMpegVideoHEVCLevel     = v4l2CIDCodecBase + 616
	v4l2CIDMpegVideoPrependSPSPPS = v4l2CIDCodecBase + 644

	// V4L2 control types and flags.
	v4l2CtrlTypeInteger        = 1
	v4l2CtrlTypeBoolean        = 2
	v4l2CtrlTypeMenu           = 3
	v4l2CtrlTypeButton         = 4
	v4l2CtrlFlagReadOnly       = 0x0004
	v4l2CtrlFlagWriteOnly      = 0x0040
	v4l2CtrlFlagExecuteOnWrite = 0x0200
	v4l2CtrlFlagNextCtrl       = 0x80000000
	v4l2CtrlIDMask             = 0x0fffffff

	// V4L2 colorspace / transfer / range constants.
	v4l2ColorspaceDefault     = 0
	v4l2ColorspaceSMPTE170M   = 1
	v4l2ColorspaceRec709      = 3
	v4l2Colorspace470SystemBG = 6
	v4l2ColorspaceJPEG        = 7
	v4l2ColorspaceSRGB        = 8
	v4l2ColorspaceBT2020      = 10
	v4l2XferFuncDefault       = 0
	v4l2XferFunc709           = 1
	v4l2XferFuncSRGB          = 2
	v4l2XferFuncNone          = 5
	v4l2XferFuncSMPTE2084     = 7
	v4l2QuantizationDefault   = 0
	v4l2QuantizationFullRange = 1
	v4l2QuantizationLimRange  = 2
	v4l2YcbcrEncDefault       = 0
	v4l2YcbcrEnc601           = 1
	v4l2YcbcrEnc709           = 2
	v4l2YcbcrEncBT2020        = 6

	// FourCC pixel formats.
	pixFmtH264     = 0x34363248 // 'H264'
	pixFmtHEVC     = 0x43564548 // 'HEVC'
	pixFmtVP8      = 0x30385056 // 'VP80'
	pixFmtVP9      = 0x30395056 // 'VP90'
	pixFmtAV1      = 0x31305641 // 'AV01'
	pixFmtAV1Frame = 0x46315641 // 'AV1F'
	pixFmtNV12     = 0x3231564e // 'NV12'
	pixFmtP010     = 0x30313050 // 'P010'
	pixFmtYU12     = 0x32315559 // 'YU12'
	pixFmtYUYV     = 0x56595559 // 'YUYV'
	pixFmtABGR32   = 0x34325241 // 'AR24'
	pixFmtXBGR32   = 0x34325258 // 'XR24'
	pixFmtARGB32   = 0x34324142 // 'BA24'
	pixFmtXRGB32   = 0x34325842 // 'BX24'
	pixFmtRGBA32   = 0x34324241 // 'AB24'
	pixFmtRGBX32   = 0x34324258 // 'XB24'

	// Disjoint mmap offset spaces so ConfigureMMap unambiguously distinguishes
	// OUTPUT and CAPTURE buffer mappings.
	outputMmapBase  = uint64(0x0000_0000)
	captureMmapBase = uint64(0x4000_0000)
	maxQueueSlots   = 32
	defaultOutBufSz = 2 * 1024 * 1024
	maxOutBufSz     = 16 * 1024 * 1024
	maxVideoWidth   = 8192
	maxVideoHeight  = 8192
)

func isOutputType(t uint32) bool {
	return t == v4l2BufTypeVideoOutput || t == v4l2BufTypeVideoOutputMplane
}

func isCaptureType(t uint32) bool {
	return t == v4l2BufTypeVideoCapture || t == v4l2BufTypeVideoCaptureMplane
}

func isMplaneType(t uint32) bool {
	return t == v4l2BufTypeVideoCaptureMplane || t == v4l2BufTypeVideoOutputMplane
}

func codecIDToFourCC(codecID uint32) (fourcc uint32, desc string, ok bool) {
	switch codecID {
	case codecH264:
		return pixFmtH264, "H.264", true
	case codecHEVC:
		return pixFmtHEVC, "HEVC", true
	case codecVP8:
		return pixFmtVP8, "VP8", true
	case codecVP9:
		return pixFmtVP9, "VP9", true
	case codecAV1:
		return pixFmtAV1, "AV1", true
	default:
		return 0, "", false
	}
}

func fourCCToCodecID(fourcc uint32) (uint32, bool) {
	switch fourcc {
	case pixFmtH264:
		return codecH264, true
	case pixFmtHEVC:
		return codecHEVC, true
	case pixFmtVP8:
		return codecVP8, true
	case pixFmtVP9:
		return codecVP9, true
	case pixFmtAV1, pixFmtAV1Frame:
		return codecAV1, true
	default:
		return 0, false
	}
}

func encPixFmtToWire(fourcc uint32) (uint32, bool) {
	switch fourcc {
	case pixFmtNV12:
		return pixfmtNV12, true
	case pixFmtABGR32:
		return pixfmtABGR32, true
	case pixFmtXBGR32:
		return pixfmtXBGR32, true
	case pixFmtARGB32:
		return pixfmtARGB32, true
	case pixFmtXRGB32:
		return pixfmtXRGB32, true
	case pixFmtRGBA32:
		return pixfmtRGBA32, true
	case pixFmtRGBX32:
		return pixfmtRGBX32, true
	default:
		return 0, false
	}
}

func camPixFmtToWire(fourcc uint32) (uint32, bool) {
	switch fourcc {
	case pixFmtNV12:
		return camPixfmtNV12, true
	case pixFmtYU12:
		return camPixfmtYU12, true
	case pixFmtYUYV:
		return camPixfmtYUYV, true
	default:
		return 0, false
	}
}

type v4l2Color struct {
	colorspace   uint32
	ycbcrEnc     uint8
	quantization uint8
	xferFunc     uint8
}

func colorMetaToV4L2(std, xfer, rng, width, height uint32) v4l2Color {
	c := v4l2Color{
		colorspace:   v4l2ColorspaceRec709,
		ycbcrEnc:     v4l2YcbcrEnc709,
		quantization: v4l2QuantizationLimRange,
		xferFunc:     v4l2XferFunc709,
	}
	switch std {
	case colorStdBT709:
		c.colorspace, c.ycbcrEnc = v4l2ColorspaceRec709, v4l2YcbcrEnc709
	case colorStdBT601PAL, colorStdBT601NTSC:
		c.colorspace, c.ycbcrEnc = v4l2ColorspaceSMPTE170M, v4l2YcbcrEnc601
	case colorStdBT2020:
		c.colorspace, c.ycbcrEnc = v4l2ColorspaceBT2020, v4l2YcbcrEncBT2020
	default:
		if width < 1280 && height < 720 {
			c.colorspace, c.ycbcrEnc = v4l2ColorspaceSMPTE170M, v4l2YcbcrEnc601
		}
	}
	switch xfer {
	case colorXferLinear:
		c.xferFunc = v4l2XferFuncNone
	case colorXferST2084:
		c.xferFunc = v4l2XferFuncSMPTE2084
	case colorXferSDRVideo, colorXferHLG:
		c.xferFunc = v4l2XferFunc709
	}
	if rng == colorRangeFull {
		c.quantization = v4l2QuantizationFullRange
	}
	return c
}

func resolveEncoderColor(req v4l2Color, width, height uint32) v4l2Color {
	c := colorMetaToV4L2(0, 0, 0, width, height)
	switch req.colorspace {
	case v4l2ColorspaceRec709:
		c = v4l2Color{
			colorspace:   v4l2ColorspaceRec709,
			ycbcrEnc:     v4l2YcbcrEnc709,
			quantization: v4l2QuantizationLimRange,
			xferFunc:     v4l2XferFunc709,
		}
	case v4l2ColorspaceSMPTE170M:
		c = v4l2Color{
			colorspace:   v4l2ColorspaceSMPTE170M,
			ycbcrEnc:     v4l2YcbcrEnc601,
			quantization: v4l2QuantizationLimRange,
			xferFunc:     v4l2XferFunc709,
		}
	case v4l2Colorspace470SystemBG:
		c = v4l2Color{
			colorspace:   v4l2Colorspace470SystemBG,
			ycbcrEnc:     v4l2YcbcrEnc601,
			quantization: v4l2QuantizationLimRange,
			xferFunc:     v4l2XferFunc709,
		}
	case v4l2ColorspaceJPEG:
		c = v4l2Color{
			colorspace:   v4l2ColorspaceJPEG,
			ycbcrEnc:     v4l2YcbcrEnc601,
			quantization: v4l2QuantizationFullRange,
			xferFunc:     v4l2XferFuncSRGB,
		}
	case v4l2ColorspaceSRGB:
		// Preserve resolution-derived limited-range video encoding defaults unless explicitly overridden.
		c.colorspace = v4l2ColorspaceSRGB
		c.xferFunc = v4l2XferFuncSRGB
	case v4l2ColorspaceBT2020:
		c = v4l2Color{
			colorspace:   v4l2ColorspaceBT2020,
			ycbcrEnc:     v4l2YcbcrEncBT2020,
			quantization: v4l2QuantizationLimRange,
			xferFunc:     v4l2XferFunc709,
		}
	}
	switch req.ycbcrEnc {
	case v4l2YcbcrEnc601:
		c.ycbcrEnc = v4l2YcbcrEnc601
		if req.colorspace == v4l2ColorspaceDefault {
			c.colorspace = v4l2ColorspaceSMPTE170M
		}
	case v4l2YcbcrEnc709:
		c.ycbcrEnc = v4l2YcbcrEnc709
		if req.colorspace == v4l2ColorspaceDefault {
			c.colorspace = v4l2ColorspaceRec709
		}
	case v4l2YcbcrEncBT2020:
		c.ycbcrEnc = v4l2YcbcrEncBT2020
		if req.colorspace == v4l2ColorspaceDefault {
			c.colorspace = v4l2ColorspaceBT2020
		}
	}
	if req.quantization == v4l2QuantizationFullRange || req.quantization == v4l2QuantizationLimRange {
		c.quantization = req.quantization
	}
	switch req.xferFunc {
	case v4l2XferFunc709, v4l2XferFuncSRGB, v4l2XferFuncNone, v4l2XferFuncSMPTE2084:
		c.xferFunc = req.xferFunc
	}
	return c
}

func v4l2ColorToWire(c v4l2Color) (std, xfer, rng uint32) {
	switch c.colorspace {
	case v4l2ColorspaceRec709:
		std = colorStdBT709
	case v4l2ColorspaceSMPTE170M, v4l2ColorspaceJPEG:
		std = colorStdBT601NTSC
	case v4l2Colorspace470SystemBG:
		std = colorStdBT601PAL
	case v4l2ColorspaceBT2020:
		std = colorStdBT2020
	case v4l2ColorspaceSRGB:
		std = colorStdBT709
	}
	switch c.ycbcrEnc {
	case v4l2YcbcrEnc601:
		if std != colorStdBT601PAL {
			std = colorStdBT601NTSC
		}
	case v4l2YcbcrEnc709:
		std = colorStdBT709
	case v4l2YcbcrEncBT2020:
		std = colorStdBT2020
	}
	switch c.xferFunc {
	case v4l2XferFuncNone:
		xfer = colorXferLinear
	case v4l2XferFuncSMPTE2084:
		xfer = colorXferST2084
	case v4l2XferFunc709, v4l2XferFuncSRGB:
		xfer = colorXferSDRVideo
	}
	switch c.quantization {
	case v4l2QuantizationFullRange:
		rng = colorRangeFull
	case v4l2QuantizationLimRange:
		rng = colorRangeLimited
	}
	return std, xfer, rng
}

func calcFrameSizeChecked(fourcc, width, height uint32) (uint32, bool) {
	if width == 0 {
		width = 16
	}
	if height == 0 {
		height = 16
	}
	pixels := uint64(width) * uint64(height)
	var bytes uint64
	switch fourcc {
	case pixFmtP010:
		if pixels > math.MaxUint64/3 {
			return 0, false
		}
		bytes = pixels * 3
	case pixFmtYUYV:
		if pixels > math.MaxUint64/2 {
			return 0, false
		}
		bytes = pixels * 2
	case pixFmtABGR32, pixFmtXBGR32, pixFmtARGB32, pixFmtXRGB32, pixFmtRGBA32, pixFmtRGBX32:
		if pixels > math.MaxUint64/4 {
			return 0, false
		}
		bytes = pixels * 4
	default:
		uvRowBytes := ((uint64(width) + 1) / 2) * 2
		uvRows := (uint64(height) + 1) / 2
		uvBytes := uvRowBytes * uvRows
		if uvBytes > math.MaxUint64-pixels {
			return 0, false
		}
		bytes = pixels + uvBytes
	}
	if bytes > math.MaxUint32 {
		return 0, false
	}
	return uint32(bytes), true
}

func calcFrameSize(fourcc, width, height uint32) uint32 {
	sz, ok := calcFrameSizeChecked(fourcc, width, height)
	if !ok {
		return math.MaxUint32
	}
	return sz
}

func defaultBytesPerLine(fourcc, width uint32) uint32 {
	switch fourcc {
	case pixFmtYUYV:
		return width * 2
	case pixFmtABGR32, pixFmtXBGR32, pixFmtARGB32, pixFmtXRGB32, pixFmtRGBA32, pixFmtRGBX32:
		return width * 4
	default:
		return width
	}
}
