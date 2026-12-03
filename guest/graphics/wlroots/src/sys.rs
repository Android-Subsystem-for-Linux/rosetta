//! Raw bindings to Debian/Ubuntu `wlroots 0.17.1`, `wayland-server`, `pixman`, `xkbcommon`,
//! and Linux input codes, plus minimal inline helpers mirroring the C macros.

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    reason = "bindgen output preserves the exact C ABI of wlroots 0.17.1 and wayland-server"
)]
pub(crate) mod raw {
    include!(concat!(env!("OUT_DIR"), "/wlr_bindings.rs"));
}

pub(crate) use raw::*;

/// Marks immutable C vtable structs containing static string pointers as `Sync`.
#[repr(transparent)]
pub(crate) struct SyncStatic<T>(pub(crate) T);

// SAFETY: wrapped values are immutable static vtables with `'static` C string pointers.
unsafe impl<T> Sync for SyncStatic<T> {}

pub(crate) const ROSETTA_PROTOCOL_VERSION: u32 = 1;
pub(crate) const ROSETTA_MAX_COMPOSE_LAYERS: usize = 256;
pub(crate) const ROSETTA_DEFAULT_SOCK_DIR: &str = "/mnt/asl/display/sock";

pub(crate) const ROSETTA_TRANSFORM_NONE: u32 = 0;
pub(crate) const ROSETTA_TRANSFORM_FLIP_H: u32 = 1;
pub(crate) const ROSETTA_TRANSFORM_FLIP_V: u32 = 2;
pub(crate) const ROSETTA_TRANSFORM_ROT_180: u32 = 3;
pub(crate) const ROSETTA_TRANSFORM_ROT_90: u32 = 4;
pub(crate) const ROSETTA_TRANSFORM_FLIP_H_ROT_90: u32 = 5;
pub(crate) const ROSETTA_TRANSFORM_FLIP_V_ROT_90: u32 = 6;
pub(crate) const ROSETTA_TRANSFORM_ROT_270: u32 = 7;

pub(crate) const fn drm_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub(crate) const DRM_FORMAT_XRGB8888: u32 = drm_fourcc(b'X', b'R', b'2', b'4');
pub(crate) const DRM_FORMAT_ARGB8888: u32 = drm_fourcc(b'A', b'R', b'2', b'4');
pub(crate) const DRM_FORMAT_XBGR8888: u32 = drm_fourcc(b'X', b'B', b'2', b'4');
pub(crate) const DRM_FORMAT_ABGR8888: u32 = drm_fourcc(b'A', b'B', b'2', b'4');
pub(crate) const DRM_MOD_LINEAR: u64 = 0;
pub(crate) const DRM_MOD_INVALID: u64 = (1u64 << 56) - 1;

/// Equivalent to Wayland's `wl_container_of(ptr, sample, member)`.
macro_rules! container_of {
    ($ptr:expr, $ty:ty, $field:ident) => {{
        let byte_ptr = ($ptr as *mut u8).sub(::core::mem::offset_of!($ty, $field));
        byte_ptr as *mut $ty
    }};
}
pub(crate) use container_of;

/// Equivalent to `static inline wl_signal_add` in `wayland-server-core.h`.
///
/// # Safety
/// `signal` and `listener` must be valid pointers and `listener` must remain pinned until removed.
pub(crate) unsafe fn wl_signal_add(signal: *mut wl_signal, listener: *mut wl_listener) {
    // SAFETY: caller guarantees `signal` and `listener` are valid pointers.
    unsafe {
        wl_list_insert((*signal).listener_list.prev, &raw mut (*listener).link);
    }
}

/// Equivalent to `static inline wl_buffer_send_release` in `wayland-server-protocol.h`.
///
/// # Safety
/// `resource` must be a live `wl_buffer` resource.
pub(crate) unsafe fn wl_buffer_send_release(resource: *mut wl_resource) {
    // SAFETY: opcode 0 is `wl_buffer.release` with no arguments.
    unsafe {
        wl_resource_post_event(resource, WL_BUFFER_RELEASE);
    }
}

pub(crate) fn box_empty(b: &wlr_box) -> bool {
    b.width <= 0 || b.height <= 0
}

pub(crate) fn fbox_empty(b: &wlr_fbox) -> bool {
    b.width <= 0.0 || b.height <= 0.0
}

pub(crate) fn sock_dir() -> String {
    std::env::var("ROSETTA_DISPLAY_SOCK_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ROSETTA_DEFAULT_SOCK_DIR.to_owned())
}
