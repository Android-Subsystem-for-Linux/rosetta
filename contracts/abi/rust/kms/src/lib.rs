#![no_std]
#![forbid(unsafe_code)]

//! Sentry 虚拟 DRM/KMS 驱动（`/dev/dri/card0`）与宿主 `GraphicsService` `KmsServer`
//! （`<socketDir>/kms`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen kms-go` 在编译期生成。

pub const KMS_WIRE_HEADER_SIZE: usize = core::mem::size_of::<KmsWireHeader>();
pub const KMS_WIRE_DISPLAY_INFO_HDR: usize = core::mem::size_of::<KmsDisplayInfoHeader>();
pub const KMS_WIRE_ADD_FB_SIZE: usize = core::mem::size_of::<KmsAddFb>();
pub const KMS_WIRE_COMMIT_HDR: usize = core::mem::size_of::<KmsCommitHeader>();
pub const KMS_WIRE_PLANE_SIZE: usize = core::mem::size_of::<KmsPlane>();
pub const KMS_WIRE_RECT_SIZE: usize = core::mem::size_of::<KmsRect>();
pub const KMS_WIRE_DIRTY_FB_HDR: usize = core::mem::size_of::<KmsDirtyFbHeader>();
pub const KMS_WIRE_FLIP_EVENT_SIZE: usize = core::mem::size_of::<KmsFlipCompleteEvent>();
pub const KMS_WIRE_VBLANK_EVENT_SIZE: usize = core::mem::size_of::<KmsVBlankEvent>();
pub const KMS_WIRE_ATTACH_PRODUCER_RESP_SIZE: usize =
    core::mem::size_of::<KmsAttachAhbProducerResp>();
pub const KMS_WIRE_IMPORT_AHB_REQ_SIZE: usize = core::mem::size_of::<KmsImportExternalAhbReq>();
pub const KMS_WIRE_IMPORT_AHB_RESP_SIZE: usize = core::mem::size_of::<KmsImportExternalAhbResp>();
pub const KMS_WIRE_RELEASE_AHB_REQ_SIZE: usize = core::mem::size_of::<KmsReleaseExternalAhbReq>();
pub const KMS_WIRE_ATTACH_CONSUMER_RESP_SIZE: usize =
    core::mem::size_of::<KmsAttachAhbConsumerResp>();
pub const KMS_WIRE_EXPORT_CB_REQ_SIZE: usize = core::mem::size_of::<KmsExportColorBufferAhbReq>();
pub const KMS_WIRE_EXPORT_CB_RESP_SIZE: usize = core::mem::size_of::<KmsExportColorBufferAhbResp>();
pub const KMS_WIRE_MAX_RECV: usize = 16_384;
pub const KMS_WIRE_MAX_RECTS: usize = 256;
pub const KMS_WIRE_MAX_FORMATS: usize = 64;
pub const KMS_NUM_PLANES: usize = 4;

// Client -> Host RPC opcodes.
pub const KMS_OP_GET_DISPLAY_INFO: u32 = 1;
pub const KMS_OP_ADD_FB: u32 = 2;
pub const KMS_OP_RM_FB: u32 = 3;
pub const KMS_OP_ATOMIC_COMMIT: u32 = 4;
pub const KMS_OP_WAIT_VBLANK: u32 = 5;
pub const KMS_OP_DIRTY_FB: u32 = 6;
pub const KMS_OP_ATTACH_AHB_PRODUCER: u32 = 7;
pub const KMS_OP_IMPORT_EXTERNAL_AHB: u32 = 8;
pub const KMS_OP_RELEASE_EXTERNAL_AHB: u32 = 9;
pub const KMS_OP_ATTACH_AHB_CONSUMER: u32 = 10;
pub const KMS_OP_EXPORT_COLOR_BUFFER_AHB: u32 = 11;

// Host -> Client async event opcodes (req_id == 0).
pub const KMS_EVENT_DISPLAY_CHANGED: u32 = 101;
pub const KMS_EVENT_FLIP_COMPLETE: u32 = 102;
pub const KMS_EVENT_VBLANK: u32 = 103;

// Buffer kinds for `KMS_OP_ADD_FB`.
pub const KMS_BUF_KIND_DUMB: u32 = 0;
pub const KMS_BUF_KIND_VIRTGPU_RES: u32 = 1;
pub const KMS_BUF_KIND_EXTERNAL_AHB: u32 = 2;

// Commit flags for `KMS_OP_ATOMIC_COMMIT`.
pub const KMS_COMMIT_FLAG_TEST_ONLY: u32 = 1 << 0;
pub const KMS_COMMIT_FLAG_ALLOW_MODESET: u32 = 1 << 1;
pub const KMS_COMMIT_FLAG_WANT_FLIP_EVENT: u32 = 1 << 2;

// Display flags packed in `KmsDisplayInfoHeader.flags`.
pub const KMS_DISPLAY_FLAG_ATTACHED: u32 = 1 << 0;
pub const KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE: u32 = 1 << 1;

// DRM plane pixel blend modes.
pub const KMS_BLEND_NONE: u32 = 0;
pub const KMS_BLEND_PREMULTIPLIED: u32 = 1;
pub const KMS_BLEND_COVERAGE: u32 = 2;

// Shared DRM FourCC pixel format codes and modifiers used across host display and guest graphics.
pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
pub const DRM_FORMAT_XBGR2101010: u32 = fourcc(b'X', b'B', b'3', b'0');
pub const DRM_FORMAT_ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');
pub const DRM_FORMAT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
pub const DRM_FORMAT_P010: u32 = fourcc(b'P', b'0', b'1', b'0');

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsWireHeader {
    pub op: u32,
    pub req_id: u32,
    pub flags: u32,
    pub payload_len: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsDisplayInfoHeader {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub mm_width: u32,
    pub mm_height: u32,
    pub generation: u32,
    pub flags: u32,
    pub num_formats: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsAddFb {
    pub fb_id: u32,
    pub buf_kind: u32,
    pub res_handle: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub pitch: u32,
    pub offset: u32,
    pub modifier: u64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsCommitHeader {
    pub commit_id: u64,
    pub active: u32,
    pub flags: u32,
    pub num_planes: u32,
    pub total_rects: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsPlane {
    pub plane_idx: u32,
    pub fb_id: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub crtc_x: i32,
    pub crtc_y: i32,
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub alpha: u32,
    pub blend_mode: u32,
    pub fence_idx: i32,
    pub damage_count: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsRect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsDirtyFbHeader {
    pub fb_id: u32,
    pub num_rects: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsFlipCompleteEvent {
    pub commit_id: u64,
    pub seq: u64,
    pub ts_ns: i64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsVBlankEvent {
    pub seq: u64,
    pub ts_ns: i64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsAttachAhbProducerResp {
    pub peer_channel_id: u64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsImportExternalAhbReq {
    pub peer_channel_id: u64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub existing_handle: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsImportExternalAhbResp {
    pub cb_handle: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsReleaseExternalAhbReq {
    pub cb_handle: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsAttachAhbConsumerResp {
    pub peer_id: u64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsExportColorBufferAhbReq {
    pub peer_id: u64,
    pub cb_handle: u32,
    pub has_acquire_fence: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct KmsExportColorBufferAhbResp {
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub reserved: u32,
}

const _: () = assert!(KMS_WIRE_HEADER_SIZE == 16);
const _: () = assert!(KMS_WIRE_DISPLAY_INFO_HDR == 32);
const _: () = assert!(KMS_WIRE_ADD_FB_SIZE == 40);
const _: () = assert!(KMS_WIRE_COMMIT_HDR == 24);
const _: () = assert!(KMS_WIRE_PLANE_SIZE == 64);
const _: () = assert!(KMS_WIRE_RECT_SIZE == 16);
const _: () = assert!(KMS_WIRE_DIRTY_FB_HDR == 8);
const _: () = assert!(KMS_WIRE_FLIP_EVENT_SIZE == 24);
const _: () = assert!(KMS_WIRE_VBLANK_EVENT_SIZE == 16);
const _: () = assert!(KMS_WIRE_ATTACH_PRODUCER_RESP_SIZE == 8);
const _: () = assert!(KMS_WIRE_IMPORT_AHB_REQ_SIZE == 48);
const _: () = assert!(KMS_WIRE_IMPORT_AHB_RESP_SIZE == 8);
const _: () = assert!(KMS_WIRE_RELEASE_AHB_REQ_SIZE == 8);
const _: () = assert!(KMS_WIRE_ATTACH_CONSUMER_RESP_SIZE == 8);
const _: () = assert!(KMS_WIRE_EXPORT_CB_REQ_SIZE == 16);
const _: () = assert!(KMS_WIRE_EXPORT_CB_RESP_SIZE == 40);
