//! Safe Rust bindings and single-threaded epoll reactor around BlueZ 5.88's
//! `LGPL-2.1-or-later` shared ATT/GATT modules (`libbluez_shared.so`).

pub mod reactor;
#[cfg(test)]
mod tests;

use std::ffi::CStr;

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    reason = "bindgen generated C FFI bindings for BlueZ LGPL shared headers"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/bluez_sys.rs"));
}

pub use reactor::{BluezReactor, ReactorPoster};

/// Bluetooth SIG Base UUID suffix (`-0000-1000-8000-00805f9b34fb`).
const BASE_UUID_TAIL: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
];

#[derive(Debug, thiserror::Error)]
pub enum BluezError {
    #[error("bluez reactor init failed (errno={errno})")]
    ReactorInit { errno: i32 },
    #[error("bluez reactor thread spawn failed: {0}")]
    ReactorSpawn(String),
    #[error("bluez reactor is stopped")]
    ReactorStopped,
    #[error("invalid UUID string: {0}")]
    InvalidUuid(String),
    #[error("bluez operation failed: {0}")]
    Failed(&'static str),
}

/// Parses a 4-, 8-, or 36-char Bluetooth UUID string into a BlueZ `bt_uuid_t`,
/// normalizing Bluetooth Base UUIDs (`0000xxxx-0000-1000-8000-00805f9b34fb`) to `BT_UUID16`.
pub fn parse_bt_uuid(raw: &str) -> Result<sys::bt_uuid_t, BluezError> {
    let trimmed = raw.trim();
    // SAFETY: All-zero `bt_uuid_t` is valid (`BT_UUID_UNSPEC` = 0, union zeroed).
    let mut out: sys::bt_uuid_t = unsafe { std::mem::zeroed() };
    match trimmed.len() {
        4 => {
            let v = u16::from_str_radix(trimmed, 16)
                .map_err(|_| BluezError::InvalidUuid(raw.to_owned()))?;
            // SAFETY: `out` is a valid aligned `bt_uuid_t`.
            unsafe { sys::bt_uuid16_create(&raw mut out, v) };
        }
        8 => {
            let v = u32::from_str_radix(trimmed, 16)
                .map_err(|_| BluezError::InvalidUuid(raw.to_owned()))?;
            // SAFETY: `out` is a valid aligned `bt_uuid_t`.
            unsafe { sys::bt_uuid32_create(&raw mut out, v) };
        }
        _ => {
            let bytes = *uuid::Uuid::parse_str(trimmed)
                .map_err(|_| BluezError::InvalidUuid(raw.to_owned()))?
                .as_bytes();
            if bytes[0] == 0 && bytes[1] == 0 && bytes[4..] == BASE_UUID_TAIL {
                let short = u16::from_be_bytes([bytes[2], bytes[3]]);
                // SAFETY: `out` is a valid aligned `bt_uuid_t`.
                unsafe { sys::bt_uuid16_create(&raw mut out, short) };
            } else {
                // SAFETY: `out` is a valid aligned `bt_uuid_t`.
                unsafe { sys::bt_uuid128_create(&raw mut out, sys::uint128_t { data: bytes }) };
            }
        }
    }
    Ok(out)
}

/// Formats a `bt_uuid_t` into a canonical lowercase 36-character UUID string.
pub fn format_bt_uuid(uuid: &sys::bt_uuid_t) -> String {
    let mut buf = [0u8; sys::MAX_LEN_UUID_STR as usize];
    // SAFETY: `uuid` is valid and `buf` has length `MAX_LEN_UUID_STR` (37).
    let rc = unsafe { sys::bt_uuid_to_string(uuid, buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return String::new();
    }
    // SAFETY: `bt_uuid_to_string` NUL-terminates `buf` on success.
    unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_string_lossy()
        .into_owned()
}
