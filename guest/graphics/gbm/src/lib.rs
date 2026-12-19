//! Minimal pure-Rust `libgbm.so.1` implementation backed directly by Linux DRM virtio-gpu
//! (`/dev/dri/renderD128`) so unmodified nested Wayland compositors (`wlroots`/`labwc`/`sway`,
//! `weston`, `kwin_wayland`, `mutter`) and `Xwayland` can allocate and import dma-buf render
//! targets on ASL.

#![allow(
    non_camel_case_types,
    clippy::missing_safety_doc,
    reason = "exported C ABI mirrors Mesa gbm.h where caller validity is the standard C contract"
)]

mod bo;
mod drm;
mod map;
mod surface;

pub use bo::*;
pub use map::*;
pub use surface::*;

use std::ffi::{c_char, c_int, c_void};
use std::ptr;

const BACKEND_NAME: &std::ffi::CStr = c"asl-virtgpu";

pub(crate) const GBM_BO_USE_PROTECTED: u32 = 1 << 5;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub(crate) const GBM_BO_IMPORT_FD: u32 = 0x5503;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub(crate) const GBM_BO_IMPORT_FD_MODIFIER: u32 = 0x5504;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub(crate) const GBM_BO_TRANSFER_READ: u32 = 1 << 0;
pub(crate) const GBM_BO_TRANSFER_WRITE: u32 = 1 << 1;
const GBM_MAX_PLANES: usize = 4;

#[repr(C)]
pub union gbm_bo_handle {
    pub ptr: *mut c_void,
    pub s32: i32,
    pub u32_: u32,
    pub s64: i64,
    pub u64_: u64,
}

#[repr(C)]
pub struct gbm_format_name_desc {
    pub name: [c_char; 5],
}

#[repr(C)]
pub struct gbm_import_fd_data {
    pub fd: c_int,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
}

#[repr(C)]
pub struct gbm_import_fd_modifier_data {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub num_fds: u32,
    pub fds: [c_int; GBM_MAX_PLANES],
    pub strides: [c_int; GBM_MAX_PLANES],
    pub offsets: [c_int; GBM_MAX_PLANES],
    pub modifier: u64,
}

pub struct gbm_device {
    pub(crate) fd: c_int,
}

pub(crate) type DestroyUserDataFn = unsafe extern "C" fn(*mut gbm_bo, *mut c_void);

pub struct gbm_bo {
    pub(crate) device: *mut gbm_device,
    #[cfg_attr(
        not(all(target_os = "linux", feature = "linux-uapi")),
        allow(dead_code)
    )]
    pub(crate) fd: c_int,
    pub(crate) bo_handle: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: u32,
    pub(crate) size: u32,
    pub(crate) format: u32,
    pub(crate) modifier: u64,
    pub(crate) planes: u32,
    pub(crate) strides: [u32; GBM_MAX_PLANES],
    pub(crate) offsets: [u32; GBM_MAX_PLANES],
    pub(crate) user_data: *mut c_void,
    pub(crate) destroy_user_data: Option<DestroyUserDataFn>,
}

// ---------------------------------------------------------------------------
// Device lifecycle & queries
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_create_device(fd: c_int) -> *mut gbm_device {
    if fd < 0 {
        return ptr::null_mut();
    }
    let mut name_buf = [0u8; 32];
    let mut ver = drm::DrmVersion {
        name_len: name_buf.len() as u64,
        name: name_buf.as_mut_ptr().cast::<c_char>(),
        ..Default::default()
    };
    // SAFETY: `fd` is non-negative and `ver` matches `drm_version` UAPI layout.
    if unsafe { drm::ioctl_retry(fd, drm::DRM_IOCTL_VERSION, &mut ver) } != 0 {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(gbm_device { fd }))
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_create_device(_fd: c_int) -> *mut gbm_device {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_device_destroy(gbm: *mut gbm_device) {
    if !gbm.is_null() {
        // SAFETY: `gbm` was allocated by `gbm_create_device`.
        unsafe { drop(Box::from_raw(gbm)) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_device_get_fd(gbm: *mut gbm_device) -> c_int {
    if gbm.is_null() {
        return -1;
    }
    // SAFETY: caller passes a live `gbm_device*`.
    unsafe { (*gbm).fd }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_device_get_backend_name(gbm: *mut gbm_device) -> *const c_char {
    if gbm.is_null() {
        return ptr::null();
    }
    BACKEND_NAME.as_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_device_is_format_supported(
    gbm: *mut gbm_device,
    format: u32,
    flags: u32,
) -> c_int {
    if gbm.is_null() || (flags & GBM_BO_USE_PROTECTED) != 0 {
        return 0;
    }
    i32::from(drm::format_info(format).is_some())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_device_get_format_modifier_plane_count(
    gbm: *mut gbm_device,
    format: u32,
    modifier: u64,
) -> c_int {
    if gbm.is_null() || !drm::modifier_supported(modifier) {
        return -1;
    }
    let Some(info) = drm::format_info(format) else {
        return -1;
    };
    info.planes as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_format_get_name(
    gbm_format: u32,
    desc: *mut gbm_format_name_desc,
) -> *mut c_char {
    if desc.is_null() {
        return ptr::null_mut();
    }
    let fourcc = drm::canonicalize_format(gbm_format);
    let bytes = fourcc.to_le_bytes();
    // SAFETY: `desc` is non-null and has space for 4 ASCII bytes + NUL.
    unsafe {
        for (i, &b) in bytes.iter().enumerate() {
            (*desc).name[i] = b as c_char;
        }
        (*desc).name[4] = 0;
        (*desc).name.as_mut_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn canonicalizes_legacy_hdr_and_yuv_formats() {
        assert_eq!(
            drm::format_info(drm::GBM_BO_FORMAT_ARGB8888).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_B8G8R8A8_UNORM)
        );
        assert_eq!(
            drm::format_info(drm::GBM_BO_FORMAT_XRGB8888).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_B8G8R8X8_UNORM)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_ABGR8888).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_R8G8B8A8_UNORM)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_XBGR8888).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_R8G8B8X8_UNORM)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_ABGR2101010).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_R10G10B10A2_UNORM)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_ABGR16161616F).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_R16G16B16A16_FLOAT)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_NV12).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_NV12)
        );
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_P010).map(|f| f.virgl),
            Some(drm::VIRGL_FORMAT_P010)
        );
        assert_eq!(drm::format_info(drm::DRM_FORMAT_NV12).unwrap().planes, 2);
        assert_eq!(
            drm::format_info(drm::DRM_FORMAT_ABGR16161616F)
                .unwrap()
                .planes,
            1
        );
    }

    #[test]
    fn prefers_tiled_layout_unless_linear_explicitly_requested() {
        assert!(!drm::select_linear_layout(0, None));
        assert!(drm::select_linear_layout(drm::GBM_BO_USE_LINEAR, None));
        assert!(drm::select_linear_layout(
            0,
            Some(&[drm::DRM_FORMAT_MOD_LINEAR])
        ));
        assert!(!drm::select_linear_layout(
            0,
            Some(&[drm::DRM_FORMAT_MOD_INVALID, drm::DRM_FORMAT_MOD_LINEAR])
        ));
    }

    #[test]
    fn formats_fourcc_name() {
        let mut desc = gbm_format_name_desc { name: [0; 5] };
        // SAFETY: `desc` is stack-allocated and valid.
        let ptr = unsafe { gbm_format_get_name(drm::GBM_BO_FORMAT_XRGB8888, &mut desc) };
        assert!(!ptr.is_null());
        // SAFETY: `gbm_format_get_name` writes a NUL-terminated 4-char FourCC string.
        assert_eq!(unsafe { CStr::from_ptr(ptr) }, c"XR24");
    }

    #[test]
    fn accepts_linear_and_invalid_modifiers() {
        assert!(drm::modifier_supported(drm::DRM_FORMAT_MOD_LINEAR));
        assert!(drm::modifier_supported(drm::DRM_FORMAT_MOD_INVALID));
        assert!(!drm::modifier_supported(1));
    }
}
