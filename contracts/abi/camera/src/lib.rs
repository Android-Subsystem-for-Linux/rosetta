#![no_std]
#![forbid(unsafe_code)]

//! Sentry `/dev/video0..N` V4L2 Capture 驱动与按需单例 `CameraTrade`
//! （`<dataDir>/run/camera/camera`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen camera-go` 在编译期生成。

pub const CAM_FACING_BACK: u32 = 0;
pub const CAM_FACING_FRONT: u32 = 1;
pub const CAM_FACING_EXTERNAL: u32 = 2;

pub const CAM_PIXFMT_NV12: u32 = 1;
pub const CAM_PIXFMT_YU12: u32 = 2;
pub const CAM_PIXFMT_YUYV: u32 = 3;

pub const CAM_STREAM_MODE_CPU_MEMFD: u32 = 0;
pub const CAM_STREAM_MODE_HW_AHB: u32 = 1;

pub const CAM_CAP_FLAG_HW_ZERO_COPY: u32 = 1 << 0;

pub const CAM_MAX_SIZES: usize = 12;
pub const CAM_NAME_LEN: usize = 32;

pub const CAM_CMD_LIST_CAMERAS: u32 = 0x0601;
pub const CAM_CMD_ATTACH_AHB_CONSUMER: u32 = 0x0602;
pub const CAM_CMD_START_STREAM: u32 = 0x0603;
pub const CAM_CMD_REGISTER_SLOT: u32 = 0x0604;
pub const CAM_CMD_QUEUE_SLOT: u32 = 0x0605;
pub const CAM_CMD_LEASE_SLOT: u32 = 0x0606;
pub const CAM_CMD_STOP_STREAM: u32 = 0x0607;

pub const CAM_RESP_OK: u32 = 0x3600;
pub const CAM_RESP_CAMERAS: u32 = 0x3601;
pub const CAM_RESP_PEER_ID: u32 = 0x3602;
pub const CAM_RESP_LEASE: u32 = 0x3606;

pub const CAM_EVT_FRAME_READY: u32 = 0x4601;
pub const CAM_EVT_ERROR: u32 = 0x4602;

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
pub struct CamMsgHeader {
    pub opcode: u32,
    pub seq: u32,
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
pub struct CamRespOk {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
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
pub struct CamRespListHeader {
    pub opcode: u32,
    pub seq: u32,
    pub count: u32,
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
pub struct CamSizeWire {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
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
pub struct CamDeviceInfoWire {
    pub camera_index: u32,
    pub facing: u32,
    pub sensor_orientation: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub num_sizes: u32,
    pub flags: u32,
    pub reserved: u32,
    pub name: [u8; CAM_NAME_LEN],
    pub sizes: [CamSizeWire; CAM_MAX_SIZES],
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
pub struct CamRespPeerId {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub reserved: u32,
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
pub struct CamStartStreamReq {
    pub opcode: u32,
    pub seq: u32,
    pub camera_index: u32,
    pub mode: u32,
    pub pixfmt: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub num_slots: u32,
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
pub struct CamRegisterSlotReq {
    pub opcode: u32,
    pub seq: u32,
    pub slot_index: u32,
    pub size: u32,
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
pub struct CamSlotReq {
    pub opcode: u32,
    pub seq: u32,
    pub slot_index: u32,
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
pub struct CamLeaseSlotReq {
    pub opcode: u32,
    pub seq: u32,
    pub slot_index: u32,
    pub reserved: u32,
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
pub struct CamRespLease {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub reserved: u32,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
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
pub struct CamEvtFrameReady {
    pub opcode: u32,
    pub reserved: u32,
    pub slot_index: u32,
    pub bytes_used: u32,
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub sequence: u32,
    pub timestamp_ns: i64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub has_fence: u32,
    pub pad: u32,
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
pub struct CamEvtError {
    pub opcode: u32,
    pub reserved: u32,
    pub errno: i32,
}

const _: () = assert!(core::mem::size_of::<CamMsgHeader>() == 8);
const _: () = assert!(core::mem::size_of::<CamRespOk>() == 16);
const _: () = assert!(core::mem::size_of::<CamRespListHeader>() == 16);
const _: () = assert!(core::mem::size_of::<CamSizeWire>() == 12);
const _: () = assert!(core::mem::size_of::<CamDeviceInfoWire>() == 216);
const _: () = assert!(core::mem::size_of::<CamRespPeerId>() == 24);
const _: () = assert!(core::mem::size_of::<CamStartStreamReq>() == 40);
const _: () = assert!(core::mem::size_of::<CamRegisterSlotReq>() == 16);
const _: () = assert!(core::mem::size_of::<CamSlotReq>() == 12);
const _: () = assert!(core::mem::size_of::<CamLeaseSlotReq>() == 24);
const _: () = assert!(core::mem::size_of::<CamRespLease>() == 48);
const _: () = assert!(core::mem::size_of::<CamEvtFrameReady>() == 80);
const _: () = assert!(core::mem::size_of::<CamEvtError>() == 12);
