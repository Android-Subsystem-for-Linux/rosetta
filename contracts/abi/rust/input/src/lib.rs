#![no_std]
#![forbid(unsafe_code)]

//! `runtime/graphics/rust/client` GameActivity 输入引擎、`GraphicsRole` `InputHub` 与 Sentry `/dev/input/event0..3`
//! （`<socketDir>/input`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen input-go` 在编译期生成。

pub const DEV_TOUCH: u8 = 0;
pub const DEV_KEYBOARD: u8 = 1;
pub const DEV_REL_MOUSE: u8 = 2;
pub const DEV_ABS_MOUSE: u8 = 3;
pub const NUM_DEVICES: usize = 4;

pub const DEV_IME_COMMIT: u8 = 0xFE;
pub const DEV_GEOMETRY: u8 = 0xFF;

pub const IME_FLAG_CLEAR_PREEDIT: u8 = 1 << 0;

pub const PACKET_HEADER_BYTES: usize = core::mem::size_of::<InputPacketHeader>();
pub const EVENT_SIZE_BYTES: usize = core::mem::size_of::<InputEventWire>();
pub const GEOMETRY_PACKET_BYTES: usize = core::mem::size_of::<GeometryPacket>();
pub const IME_HEADER_BYTES: usize = core::mem::size_of::<ImeCommitHeader>();

pub const MAX_EVENTS_PER_PACKET: usize = 255;
pub const ABS_MAX: i32 = 65_535;
pub const MAX_TOUCH_SLOTS: usize = 10;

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
pub struct InputPacketHeader {
    pub dev_idx: u8,
    pub count: u8,
    pub reserved: [u8; 2],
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
pub struct InputEventWire {
    pub sec: i64,
    pub usec: i64,
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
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
pub struct GeometryPacket {
    pub dev_idx: u8,
    pub reserved: [u8; 3],
    pub width_mm: u32,
    pub height_mm: u32,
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
pub struct ImeCommitHeader {
    pub dev_idx: u8,
    pub flags: u8,
    pub reserved: [u8; 2],
    pub delete_before: i32,
    pub delete_after: i32,
    pub preedit_len: u32,
    pub commit_len: u32,
}

const _: () = assert!(PACKET_HEADER_BYTES == 4);
const _: () = assert!(EVENT_SIZE_BYTES == 24);
const _: () = assert!(GEOMETRY_PACKET_BYTES == 12);
const _: () = assert!(IME_HEADER_BYTES == 20);
