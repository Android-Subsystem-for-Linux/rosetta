//go:build linux || android

// Package v4l2 implements a Linux V4L2 M2M stateful video decoder device
// (/dev/video0, char 81:0) in gVisor Sentry bridging standard V4L2 ioctls and
// zero-copy PRIME dma-buf export to the host DisplayRole hardware MediaCodec
// video server (<socketDir>/video).
package v4l2

import (
	"encoding/binary"
	"math"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	// CharMajor and VideoMinor identify /dev/video0 per Linux V4L2 ABI.
	CharMajor  = 81
	VideoMinor = 0

	// Linux ARM64 V4L2 ioctl command numbers (verified against Linux UAPI videodev2.h).
	vidiocQueryCap         = 0x80685600
	vidiocEnumFmt          = 0xc0405602
	vidiocGFmt             = 0xc0d05604
	vidiocSFmt             = 0xc0d05605
	vidiocReqBufs          = 0xc0145608
	vidiocQueryBuf         = 0xc0585609
	vidiocQBuf             = 0xc058560f
	vidiocExpBuf           = 0xc0405610
	vidiocDQBuf            = 0xc0585611
	vidiocStreamOn         = 0x40045612
	vidiocStreamOff        = 0x40045613
	vidiocGParm            = 0xc0cc5615
	vidiocSParm            = 0xc0cc5616
	vidiocGCtrl            = 0xc008561b
	vidiocSCtrl            = 0xc008561c
	vidiocQueryCtrl        = 0xc0445624
	vidiocTryFmt           = 0xc0d05640
	vidiocGExtCtrls        = 0xc0205647
	vidiocEnumFrameSizes   = 0xc02c564a
	vidiocDQEvent          = 0x80885659
	vidiocSubscribeEvent   = 0x4020565a
	vidiocUnsubscribeEvent = 0x4020565b
	vidiocGSelection       = 0xc040565e
	vidiocSSelection       = 0xc040565f
	vidiocDecoderCmd       = 0xc0485660
	vidiocTryDecoderCmd    = 0xc0485661

	// DMA-BUF and sync_file ioctl commands (shared Linux UAPI).
	dmaBufIoctlSync           = 0x40086200
	dmaBufSetNameA            = 0x40046201
	dmaBufSetNameB            = 0x40086201
	dmaBufIoctlExportSyncFile = 0xc0086202
	syncIocFileInfo           = 0xc0383e04

	dmaBufSyncRead      = 1 << 0
	dmaBufSyncWrite     = 2 << 0
	dmaBufSyncRW        = dmaBufSyncRead | dmaBufSyncWrite
	dmaBufSyncEnd       = 1 << 2
	dmaBufSyncValidMask = dmaBufSyncRW | dmaBufSyncEnd

	// Linux ARM64 V4L2 struct sizes.
	sizeCapability        = 104
	sizeFmtDesc           = 64
	sizeFormat            = 208
	sizeRequestBuffers    = 20
	sizeBuffer            = 88
	sizePlane             = 64
	sizeExportBuffer      = 64
	sizeSelection         = 64
	sizeEvent             = 136
	sizeEventSubscription = 32
	sizeDecoderCmd        = 72
	sizeFrmSizeEnum       = 44
	sizeControl           = 8
	sizeQueryCtrl         = 68
	sizeExtControls       = 32
	sizeExtControl        = 20
	sizeStreamParm        = 204
	sizeSyncFileInfo      = 56
	sizeSyncFenceInfo     = 80

	// Field offsets inside Linux ARM64 V4L2 structs.
	offFormatFmt          = 8
	offMplanePlaneFmt     = 20
	offMplaneNumPlanes    = 180
	offMplaneFlags        = 181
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
	offEventID       = 96
	offFrmSizeU      = 12
	offExtCtrlsPtr   = 24
	offExtCtrlVal    = 12

	// V4L2 capabilities.
	v4l2CapVideoM2MMplane = 0x00004000
	v4l2CapVideoM2M       = 0x00008000
	v4l2CapStreaming      = 0x04000000
	v4l2CapDeviceCaps     = 0x80000000
	v4l2DeviceCaps        = v4l2CapVideoM2MMplane | v4l2CapVideoM2M | v4l2CapStreaming

	// V4L2 buffer types.
	v4l2BufTypeVideoCapture       = 1
	v4l2BufTypeVideoOutput        = 2
	v4l2BufTypeVideoCaptureMplane = 9
	v4l2BufTypeVideoOutputMplane  = 10

	// V4L2 memory & buffer capability flags.
	v4l2MemoryMmap          = 1
	v4l2BufCapSupportsMmap  = 1 << 0
	v4l2FieldNone           = 1
	v4l2FmtFlagCompressed   = 1 << 0
	v4l2FmtFlagDynRes       = 1 << 3
	v4l2FrmSizeTypeStepwise = 3

	// V4L2 buffer flags.
	v4l2BufFlagMapped        = 0x00000001
	v4l2BufFlagQueued        = 0x00000002
	v4l2BufFlagDone          = 0x00000004
	v4l2BufFlagKeyframe      = 0x00000008
	v4l2BufFlagError         = 0x00000040
	v4l2BufFlagTimestampCopy = 0x00004000
	v4l2BufFlagLast          = 0x00100000

	// V4L2 events.
	v4l2EventAll             = 0
	v4l2EventEOS             = 2
	v4l2EventSourceChange    = 5
	v4l2EventSrcChResolution = 1 << 0

	// V4L2 decoder commands.
	v4l2DecCmdStart = 0
	v4l2DecCmdStop  = 1

	// V4L2 selection targets.
	v4l2SelTgtCrop           = 0x0000
	v4l2SelTgtCropDefault    = 0x0001
	v4l2SelTgtCropBounds     = 0x0002
	v4l2SelTgtCompose        = 0x0100
	v4l2SelTgtComposeDefault = 0x0101
	v4l2SelTgtComposeBounds  = 0x0102
	v4l2SelTgtComposePadded  = 0x0103

	// V4L2 controls.
	v4l2CIDMinBuffersForCapture = 0x00980927
	v4l2CtrlTypeInteger         = 1
	v4l2CtrlFlagReadOnly        = 0x0004

	// V4L2 colorspace / transfer / range constants.
	v4l2ColorspaceSMPTE170M   = 1
	v4l2ColorspaceRec709      = 3
	v4l2ColorspaceBT2020      = 10
	v4l2XferFunc709           = 1
	v4l2XferFuncNone          = 5
	v4l2XferFuncSMPTE2084     = 7
	v4l2QuantizationFullRange = 1
	v4l2QuantizationLimRange  = 2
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

	// Host video wire protocol constants (matching runtime/display/native/src/video/protocol.rs).
	codecH264 = 1
	codecHEVC = 2
	codecVP8  = 3
	codecVP9  = 4
	codecAV1  = 5

	codecFlag10BitP010 = 1 << 0

	videoCreateFlagCPUReadable = 1 << 0
	videoCreateFlag10Bit       = 1 << 1

	videoInputFlagKeyframe = 1 << 0
	videoInputFlagEOS      = 1 << 2

	videoCmdQueryCaps      = 0x0501
	videoCmdCreate         = 0x0502
	videoCmdQueueInput     = 0x0503
	videoCmdQueueCapture   = 0x0504
	videoCmdReleaseCapture = 0x0505
	videoCmdFlush          = 0x0506
	videoCmdDrain          = 0x0507
	videoCmdReadFrame      = 0x0508
	videoCmdDestroy        = 0x0509

	videoRespOK   = 0x3500
	videoRespCaps = 0x3501

	videoEvtInputDone    = 0x4501
	videoEvtOutputReady  = 0x4502
	videoEvtSourceChange = 0x4503
	videoEvtEOS          = 0x4504
	videoEvtError        = 0x4505

	// Android MediaFormat.KEY_COLOR_* constants sent by host.
	colorStdBT709     = 1
	colorStdBT601PAL  = 2
	colorStdBT601NTSC = 4
	colorStdBT2020    = 6

	colorXferLinear   = 1
	colorXferSDRVideo = 3
	colorXferST2084   = 6
	colorXferHLG      = 7

	colorRangeFull    = 1
	colorRangeLimited = 2

	// Disjoint mmap offset spaces on /dev/video0 so ConfigureMMap unambiguously
	// distinguishes OUTPUT and CAPTURE buffer mappings.
	outputMmapBase  = uint64(0x0000_0000)
	captureMmapBase = uint64(0x4000_0000)
	maxQueueSlots   = 32
	defaultOutBufSz = 2 * 1024 * 1024
	maxOutBufSz     = 16 * 1024 * 1024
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

func copyInStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, dst []byte) error {
	clear(dst)
	got, err := io.CopyIn(ctx, addr, dst, usermem.IOOpts{})
	if err != nil {
		return err
	}
	if got != len(dst) {
		return linuxerr.EFAULT
	}
	return nil
}

func copyOutStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, src []byte) error {
	put, err := io.CopyOut(ctx, addr, src, usermem.IOOpts{})
	if err != nil {
		return err
	}
	if put != len(src) {
		return linuxerr.EFAULT
	}
	return nil
}

func u32At(b []byte, off int) uint32    { return binary.LittleEndian.Uint32(b[off : off+4]) }
func u64At(b []byte, off int) uint64    { return binary.LittleEndian.Uint64(b[off : off+8]) }
func i64At(b []byte, off int) int64     { return int64(binary.LittleEndian.Uint64(b[off : off+8])) }
func put32(b []byte, off int, v uint32) { binary.LittleEndian.PutUint32(b[off:off+4], v) }
func putI64(b []byte, off int, v int64) { binary.LittleEndian.PutUint64(b[off:off+8], uint64(v)) }

func pageRoundUp(size uint64) (uint64, bool) {
	pageSize := uint64(hostarch.PageSize)
	if size == 0 || size > math.MaxUint64-pageSize {
		return 0, false
	}
	return (size + pageSize - 1) &^ (pageSize - 1), true
}

func errnoToError(status int32) error {
	if status >= 0 {
		return nil
	}
	return unix.Errno(-status)
}
