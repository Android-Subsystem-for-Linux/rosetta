//go:build linux || android

package virtgpu

import "math"

const (
	// Additional core DRM ioctl numbers (_IOC_NR).
	drmNRGetUnique         = 0x01
	drmNRGetMagic          = 0x02
	drmNRSetClientCap      = 0x0d
	drmNRAuthMagic         = 0x11
	drmNRSetMaster         = 0x1e
	drmNRDropMaster        = 0x1f
	drmNRWaitVBlank        = 0x3a
	drmNRCrtcGetSequence   = 0x3b
	drmNRCrtcQueueSequence = 0x3c

	// KMS mode-setting ioctl numbers (_IOC_NR).
	drmNRModeGetResources      = 0xa0
	drmNRModeGetCrtc           = 0xa1
	drmNRModeSetCrtc           = 0xa2
	drmNRModeCursor            = 0xa3
	drmNRModeGetGamma          = 0xa4
	drmNRModeSetGamma          = 0xa5
	drmNRModeGetEncoder        = 0xa6
	drmNRModeGetConnector      = 0xa7
	drmNRModeGetProperty       = 0xaa
	drmNRModeSetProperty       = 0xab
	drmNRModeGetPropBlob       = 0xac
	drmNRModeGetFB             = 0xad
	drmNRModeAddFB             = 0xae
	drmNRModeRmFB              = 0xaf
	drmNRModePageFlip          = 0xb0
	drmNRModeDirtyFB           = 0xb1
	drmNRModeCreateDumb        = 0xb2
	drmNRModeMapDumb           = 0xb3
	drmNRModeDestroyDumb       = 0xb4
	drmNRModeGetPlaneResources = 0xb5
	drmNRModeGetPlane          = 0xb6
	drmNRModeSetPlane          = 0xb7
	drmNRModeAddFB2            = 0xb8
	drmNRModeObjGetProperties  = 0xb9
	drmNRModeObjSetProperty    = 0xba
	drmNRModeCursor2           = 0xbb
	drmNRModeAtomic            = 0xbc
	drmNRModeCreatePropBlob    = 0xbd
	drmNRModeDestroyPropBlob   = 0xbe
	drmNRModeGetFB2            = 0xce
	drmNRModeCloseFB           = 0xd0

	// Additional DRM_CAP_* identifiers.
	drmCapVBlankHighCrtc      = 0x2
	drmCapDumbPreferredDepth  = 0x3
	drmCapDumbPreferShadow    = 0x4
	drmCapAsyncPageFlip       = 0x7
	drmCapCursorWidth         = 0x8
	drmCapCursorHeight        = 0x9
	drmCapAddFB2Modifiers     = 0x10
	drmCapPageFlipTarget      = 0x11
	drmCapCrtcInVBlankEvent   = 0x12
	drmCapAtomicAsyncPageFlip = 0x15

	// DRM_CLIENT_CAP_* identifiers.
	drmClientCapStereo3D            = 1
	drmClientCapUniversalPlanes     = 2
	drmClientCapAtomic              = 3
	drmClientCapAspectRatio         = 4
	drmClientCapWritebackConnectors = 5
	drmClientCapCursorPlaneHotspot  = 6

	// DRM_MODE_OBJECT_* types.
	drmModeObjectAny       = 0
	drmModeObjectCrtc      = 0xcccccccc
	drmModeObjectConnector = 0xc0c0c0c0
	drmModeObjectEncoder   = 0xe0e0e0e0
	drmModeObjectFB        = 0xfbfbfbfb
	drmModeObjectPlane     = 0xeeeeeeee

	// DRM_MODE_PROP_* flags.
	drmModePropRange       = 1 << 1
	drmModePropImmutable   = 1 << 2
	drmModePropEnum        = 1 << 3
	drmModePropBlob        = 1 << 4
	drmModePropObject      = 1 << 6
	drmModePropSignedRange = 2 << 6
	drmModePropAtomic      = 0x8000_0000

	// Connector/encoder/plane constants.
	drmModeConnectorDSI      = 16
	drmModeEncoderDSI        = 6
	drmConnectorConnected    = 1
	drmConnectorDisconnected = 2
	drmSubpixelUnknown       = 1

	drmPlaneTypeOverlay = 0
	drmPlaneTypePrimary = 1
	drmPlaneTypeCursor  = 2

	// Mode flags and types.
	drmModeFlagPHSync    = 1 << 0
	drmModeFlagPVSync    = 1 << 2
	drmModeTypePreferred = 1 << 3
	drmModeTypeDriver    = 1 << 6

	// Framebuffer flags.
	drmModeFBInterlaced = 1 << 0
	drmModeFBModifiers  = 1 << 1

	// Cursor flags.
	drmModeCursorBO   = 0x01
	drmModeCursorMove = 0x02

	// Page-flip and atomic flags.
	drmModePageFlipEvent          = 0x0001
	drmModePageFlipAsync          = 0x0002
	drmModePageFlipTargetAbsolute = 0x0004
	drmModePageFlipTargetRelative = 0x0008
	drmModeAtomicTestOnly         = 0x0100
	drmModeAtomicNonblock         = 0x0200
	drmModeAtomicAllowModeset     = 0x0400
	drmModeAtomicValidFlags       = drmModePageFlipEvent | drmModePageFlipAsync |
		drmModeAtomicTestOnly | drmModeAtomicNonblock | drmModeAtomicAllowModeset

	// VBlank / CRTC sequence constants.
	drmVBlankAbsolute      = 0x0
	drmVBlankRelative      = 0x1
	drmVBlankTypesMask     = drmVBlankAbsolute | drmVBlankRelative
	drmVBlankHighCrtcMask  = 0x0000_003e
	drmVBlankHighCrtcShift = 1
	drmVBlankEvent         = 0x0400_0000
	drmVBlankNextOnMiss    = 0x1000_0000
	drmVBlankSecondary     = 0x2000_0000

	drmCrtcSequenceRelative   = 0x1
	drmCrtcSequenceNextOnMiss = 0x2

	// DRM event types & sizes.
	drmEventVBlank       = 0x01
	drmEventFlipComplete = 0x02
	drmEventCrtcSequence = 0x03
	sizeDrmEventVBlank   = 32
	sizeDrmEventCrtcSeq  = 32

	// Linux UAPI KMS struct sizes (64-bit little-endian).
	sizeDrmUnique             = 16
	sizeDrmAuth               = 4
	sizeDrmSetClientCap       = 16
	sizeDrmWaitVBlank         = 24
	sizeDrmCrtcGetSequence    = 24
	sizeDrmCrtcQueueSequence  = 24
	sizeDrmModeInfo           = 68
	sizeDrmModeCardRes        = 64
	sizeDrmModeCrtc           = 104
	sizeDrmModeSetPlane       = 48
	sizeDrmModeGetPlane       = 32
	sizeDrmModeGetPlaneRes    = 16
	sizeDrmModeGetEncoder     = 20
	sizeDrmModeGetConnector   = 80
	sizeDrmModeGetProperty    = 64
	sizeDrmModePropEnum       = 40
	sizeDrmModeSetProperty    = 16
	sizeDrmModeObjGetProps    = 32
	sizeDrmModeObjSetProp     = 24
	sizeDrmModeGetBlob        = 16
	sizeDrmModeCreateBlob     = 16
	sizeDrmModeDestroyBlob    = 4
	sizeDrmModeFBCmd          = 28
	sizeDrmModeFBCmd2         = 104
	sizeDrmModeFBDirtyCmd     = 24
	sizeDrmModeCursor         = 28
	sizeDrmModeCursor2        = 36
	sizeDrmModePageFlip       = 24
	sizeDrmModeCreateDumb     = 32
	sizeDrmModeMapDumb        = 16
	sizeDrmModeDestroyDumb    = 4
	sizeDrmModeAtomic         = 56
	sizeDrmModeCloseFB        = 8
	sizeDrmModeRect           = 16
	sizeDrmClipRect           = 8
	sizeDrmFormatModifierBlob = 24
	sizeDrmFormatModifier     = 24

	// DRM format modifiers.
	drmFormatModLinear  = uint64(0)
	drmFormatModInvalid = uint64(0x00ff_ffff_ffff_ffff)

	// Virtual hardware topology object IDs.
	kmsConnectorID   = 31
	kmsEncoderID     = 32
	kmsCrtcID        = 33
	kmsPlaneBaseID   = 40
	kmsNumPlanes     = 4
	kmsPlanePrimary  = 0
	kmsPlaneOverlay0 = 1
	kmsPlaneOverlay1 = 2
	kmsPlaneCursor   = 3

	kmsCursorDim   = 64
	kmsMaxDim      = 16384
	kmsMaxBlobSize = 1 << 20
	kmsMaxDamage   = 256

	// Fixed property IDs.
	propConnCrtcID           = 1
	propConnDPMS             = 2
	propConnEDID             = 3
	propConnLinkStatus       = 4
	propConnNonDesktop       = 5
	propConnPanelOrientation = 6
	propCrtcActive           = 7
	propCrtcModeID           = 8
	propCrtcOutFencePtr      = 9
	propPlaneType            = 10
	propPlaneFbID            = 11
	propPlaneCrtcID          = 12
	propPlaneSrcX            = 13
	propPlaneSrcY            = 14
	propPlaneSrcW            = 15
	propPlaneSrcH            = 16
	propPlaneCrtcX           = 17
	propPlaneCrtcY           = 18
	propPlaneCrtcW           = 19
	propPlaneCrtcH           = 20
	propPlaneInFormats       = 21
	propPlaneInFenceFD       = 22
	propPlaneFbDamageClips   = 23
	propPlaneZpos0           = 24
	propPlaneZpos1           = 25
	propPlaneZpos2           = 26
	propPlaneZpos3           = 27
	propPlaneHotspotX        = 28
	propPlaneHotspotY        = 29
	propPlaneAlpha           = 30
	propPlanePixelBlendMode  = 31
)

func fourcc(a, b, c, d byte) uint32 {
	return uint32(a) | uint32(b)<<8 | uint32(c)<<16 | uint32(d)<<24
}

var (
	drmFormatXRGB8888      = fourcc('X', 'R', '2', '4')
	drmFormatARGB8888      = fourcc('A', 'R', '2', '4')
	drmFormatXBGR8888      = fourcc('X', 'B', '2', '4')
	drmFormatABGR8888      = fourcc('A', 'B', '2', '4')
	drmFormatRGB565        = fourcc('R', 'G', '1', '6')
	drmFormatABGR2101010   = fourcc('A', 'B', '3', '0')
	drmFormatXBGR2101010   = fourcc('X', 'B', '3', '0')
	drmFormatABGR16161616F = fourcc('A', 'B', '4', 'H')
	drmFormatNV12          = fourcc('N', 'V', '1', '2')
	drmFormatP010          = fourcc('P', '0', '1', '0')
)

func defaultPrimaryFormats() []uint32 {
	return []uint32{
		drmFormatABGR8888,
		drmFormatXBGR8888,
		drmFormatXRGB8888,
		drmFormatARGB8888,
		drmFormatRGB565,
		drmFormatABGR2101010,
		drmFormatXBGR2101010,
		drmFormatABGR16161616F,
	}
}

func defaultOverlayFormats(primary []uint32) []uint32 {
	out := make([]uint32, 0, len(primary)+2)
	out = append(out, primary...)
	out = append(out, drmFormatNV12, drmFormatP010)
	return out
}

func defaultCursorFormats() []uint32 {
	return []uint32{drmFormatABGR8888, drmFormatARGB8888}
}

type propEnumDef struct {
	val  uint64
	name string
}

type propDef struct {
	id     uint32
	name   string
	flags  uint32
	values []uint64
	enums  []propEnumDef
}

var kmsPropertyDefs = map[uint32]propDef{
	propConnCrtcID: {
		id: propConnCrtcID, name: "CRTC_ID",
		flags:  drmModePropObject | drmModePropAtomic,
		values: []uint64{drmModeObjectCrtc},
	},
	propConnDPMS: {
		id: propConnDPMS, name: "DPMS",
		flags: drmModePropEnum,
		enums: []propEnumDef{
			{0, "On"}, {1, "Standby"}, {2, "Suspend"}, {3, "Off"},
		},
	},
	propConnEDID: {
		id: propConnEDID, name: "EDID",
		flags: drmModePropBlob | drmModePropImmutable,
	},
	propConnLinkStatus: {
		id: propConnLinkStatus, name: "link-status",
		flags: drmModePropEnum,
		enums: []propEnumDef{{0, "Good"}, {1, "Bad"}},
	},
	propConnNonDesktop: {
		id: propConnNonDesktop, name: "non-desktop",
		flags:  drmModePropRange | drmModePropImmutable,
		values: []uint64{0, 1},
	},
	propConnPanelOrientation: {
		id: propConnPanelOrientation, name: "panel orientation",
		flags: drmModePropEnum | drmModePropImmutable,
		enums: []propEnumDef{
			{0, "Normal"}, {1, "Upside Down"}, {2, "Left Side Up"}, {3, "Right Side Up"},
		},
	},
	propCrtcActive: {
		id: propCrtcActive, name: "ACTIVE",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, 1},
	},
	propCrtcModeID: {
		id: propCrtcModeID, name: "MODE_ID",
		flags: drmModePropBlob | drmModePropAtomic,
	},
	propCrtcOutFencePtr: {
		id: propCrtcOutFencePtr, name: "OUT_FENCE_PTR",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxUint64},
	},
	propPlaneType: {
		id: propPlaneType, name: "type",
		flags: drmModePropEnum | drmModePropImmutable,
		enums: []propEnumDef{
			{drmPlaneTypeOverlay, "Overlay"},
			{drmPlaneTypePrimary, "Primary"},
			{drmPlaneTypeCursor, "Cursor"},
		},
	},
	propPlaneFbID: {
		id: propPlaneFbID, name: "FB_ID",
		flags:  drmModePropObject | drmModePropAtomic,
		values: []uint64{drmModeObjectFB},
	},
	propPlaneCrtcID: {
		id: propPlaneCrtcID, name: "CRTC_ID",
		flags:  drmModePropObject | drmModePropAtomic,
		values: []uint64{drmModeObjectCrtc},
	},
	propPlaneSrcX: {
		id: propPlaneSrcX, name: "SRC_X",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxUint32},
	},
	propPlaneSrcY: {
		id: propPlaneSrcY, name: "SRC_Y",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxUint32},
	},
	propPlaneSrcW: {
		id: propPlaneSrcW, name: "SRC_W",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxUint32},
	},
	propPlaneSrcH: {
		id: propPlaneSrcH, name: "SRC_H",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxUint32},
	},
	propPlaneCrtcX: {
		id: propPlaneCrtcX, name: "CRTC_X",
		flags:  drmModePropSignedRange | drmModePropAtomic,
		values: []uint64{s64ToU64(math.MinInt32), math.MaxInt32},
	},
	propPlaneCrtcY: {
		id: propPlaneCrtcY, name: "CRTC_Y",
		flags:  drmModePropSignedRange | drmModePropAtomic,
		values: []uint64{s64ToU64(math.MinInt32), math.MaxInt32},
	},
	propPlaneCrtcW: {
		id: propPlaneCrtcW, name: "CRTC_W",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxInt32},
	},
	propPlaneCrtcH: {
		id: propPlaneCrtcH, name: "CRTC_H",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, math.MaxInt32},
	},
	propPlaneInFormats: {
		id: propPlaneInFormats, name: "IN_FORMATS",
		flags: drmModePropBlob | drmModePropImmutable,
	},
	propPlaneInFenceFD: {
		id: propPlaneInFenceFD, name: "IN_FENCE_FD",
		flags:  drmModePropSignedRange | drmModePropAtomic,
		values: []uint64{s64ToU64(-1), math.MaxInt32},
	},
	propPlaneFbDamageClips: {
		id: propPlaneFbDamageClips, name: "FB_DAMAGE_CLIPS",
		flags: drmModePropBlob | drmModePropAtomic,
	},
	propPlaneZpos0: {
		id: propPlaneZpos0, name: "zpos",
		flags:  drmModePropRange | drmModePropImmutable,
		values: []uint64{0, 0},
	},
	propPlaneZpos1: {
		id: propPlaneZpos1, name: "zpos",
		flags:  drmModePropRange | drmModePropImmutable,
		values: []uint64{1, 1},
	},
	propPlaneZpos2: {
		id: propPlaneZpos2, name: "zpos",
		flags:  drmModePropRange | drmModePropImmutable,
		values: []uint64{2, 2},
	},
	propPlaneZpos3: {
		id: propPlaneZpos3, name: "zpos",
		flags:  drmModePropRange | drmModePropImmutable,
		values: []uint64{3, 3},
	},
	propPlaneHotspotX: {
		id: propPlaneHotspotX, name: "HOTSPOT_X",
		flags:  drmModePropSignedRange | drmModePropAtomic,
		values: []uint64{s64ToU64(math.MinInt32), math.MaxInt32},
	},
	propPlaneHotspotY: {
		id: propPlaneHotspotY, name: "HOTSPOT_Y",
		flags:  drmModePropSignedRange | drmModePropAtomic,
		values: []uint64{s64ToU64(math.MinInt32), math.MaxInt32},
	},
	propPlaneAlpha: {
		id: propPlaneAlpha, name: "alpha",
		flags:  drmModePropRange | drmModePropAtomic,
		values: []uint64{0, 0xffff},
	},
	propPlanePixelBlendMode: {
		id: propPlanePixelBlendMode, name: "pixel blend mode",
		flags: drmModePropEnum | drmModePropAtomic,
		enums: []propEnumDef{
			{0, "None"}, {1, "Pre-multiplied"}, {2, "Coverage"},
		},
	},
}
