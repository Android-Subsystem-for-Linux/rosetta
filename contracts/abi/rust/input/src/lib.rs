#![no_std]
#![forbid(unsafe_code)]

//! `runtime/graphics/rust/client` GameActivity 输入引擎、`GraphicsService` `InputHub` 与 Sentry `/dev/input/event0..6`
//! （`<socketDir>/input`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen input-go` 在编译期生成。

pub const DEV_TOUCH: u8 = 0;
pub const DEV_KEYBOARD: u8 = 1;
pub const DEV_REL_MOUSE: u8 = 2;
pub const DEV_ABS_MOUSE: u8 = 3;
pub const DEV_STYLUS: u8 = 4;
pub const DEV_GRAPHICS_TABLET: u8 = 5;
pub const DEV_TOUCHPAD: u8 = 6;
pub const NUM_DEVICES: usize = 7;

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
pub const PRESSURE_MAX: i32 = 4_095;
/// Unsigned magnitude for `ABS_TILT_X` / `ABS_TILT_Y`; both Rust and Go derive `[-TILT_MAX, +TILT_MAX]`.
pub const TILT_MAX: i32 = 90;
pub const DISTANCE_MAX: i32 = 255;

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
    pub target_dev_idx: u8,
    pub reserved: [u8; 2],
    pub width_mm: u32,
    pub height_mm: u32,
}

impl GeometryPacket {
    #[must_use]
    pub const fn new(target_dev_idx: u8, width_mm: u32, height_mm: u32) -> Self {
        Self {
            dev_idx: DEV_GEOMETRY,
            target_dev_idx,
            reserved: [0; 2],
            width_mm,
            height_mm,
        }
    }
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
const _: () = assert!(core::mem::align_of::<InputPacketHeader>() == 1);
const _: () = assert!(core::mem::align_of::<InputEventWire>() == 8);
const _: () = assert!(core::mem::align_of::<GeometryPacket>() == 4);
const _: () = assert!(core::mem::align_of::<ImeCommitHeader>() == 4);
const _: () = assert!(core::mem::offset_of!(GeometryPacket, dev_idx) == 0);
const _: () = assert!(core::mem::offset_of!(GeometryPacket, target_dev_idx) == 1);
const _: () = assert!(core::mem::offset_of!(GeometryPacket, reserved) == 2);
const _: () = assert!(core::mem::offset_of!(GeometryPacket, width_mm) == 4);
const _: () = assert!(core::mem::offset_of!(GeometryPacket, height_mm) == 8);
const _: () = assert!(NUM_DEVICES == 7);
const _: () = assert!(PRESSURE_MAX > 0 && TILT_MAX > 0 && DISTANCE_MAX > 0);

#[cfg(test)]
mod tests {
    use super::*;
    use zerocopy::{FromBytes, IntoBytes};

    #[test]
    fn geometry_packet_wire_layout() {
        let pkt = GeometryPacket::new(DEV_GRAPHICS_TABLET, 0x0102_0304, 0x0506_0708);
        let bytes = pkt.as_bytes();
        assert_eq!(bytes.len(), GEOMETRY_PACKET_BYTES);
        assert_eq!(bytes[0], DEV_GEOMETRY);
        assert_eq!(bytes[1], DEV_GRAPHICS_TABLET);
        assert_eq!(&bytes[2..4], &[0, 0]);
        assert_eq!(&bytes[4..8], &0x0102_0304u32.to_le_bytes());
        assert_eq!(&bytes[8..12], &0x0506_0708u32.to_le_bytes());
        assert_eq!(GeometryPacket::read_from_bytes(bytes), Ok(pkt));
    }

    #[test]
    fn device_indices_cover_zero_to_num_devices() {
        let devices = [
            DEV_TOUCH,
            DEV_KEYBOARD,
            DEV_REL_MOUSE,
            DEV_ABS_MOUSE,
            DEV_STYLUS,
            DEV_GRAPHICS_TABLET,
            DEV_TOUCHPAD,
        ];
        assert_eq!(devices.len(), NUM_DEVICES);
        for (idx, dev) in devices.into_iter().enumerate() {
            assert_eq!(usize::from(dev), idx);
            assert_ne!(dev, DEV_IME_COMMIT);
            assert_ne!(dev, DEV_GEOMETRY);
        }
    }
}
