//! Runtime `AHardwareBuffer_isSupported` (API 29+) probing for `zwp_linux_dmabuf_v1`
//! format and scanout/linear tranche advertisement.

use std::ffi::c_int;

use log::info;

use crate::pixel::{
    CORE_8BIT_DMABUF_FORMATS, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DmabufFormatSet,
};

const AHB_FMT_R8G8B8A8: u32 = 1;
const AHB_FMT_R8G8B8X8: u32 = 2;
const AHB_FMT_BGRA_8888: u32 = 5;
const AHB_FMT_R16G16B16A16_FLOAT: u32 = 0x16;
const AHB_FMT_Y8CB8CR8_420: u32 = 0x23;
const AHB_FMT_R10G10B10A2_UNORM: u32 = 0x2b;
const AHB_FMT_YCBCR_P010: u32 = 0x36;

const AHB_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
const AHB_USAGE_COMPOSER_OVERLAY: u64 = 1 << 11;

type IsSupportedFn = unsafe extern "C" fn(*const ndk_sys::AHardwareBuffer_Desc) -> c_int;

const CANDIDATES: &[(u32, u32)] = &[
    (DRM_FORMAT_ABGR8888, AHB_FMT_R8G8B8A8),
    (DRM_FORMAT_XBGR8888, AHB_FMT_R8G8B8X8),
    (DRM_FORMAT_ARGB8888, AHB_FMT_BGRA_8888),
    (DRM_FORMAT_XRGB8888, AHB_FMT_BGRA_8888),
    (DRM_FORMAT_ABGR2101010, AHB_FMT_R10G10B10A2_UNORM),
    (DRM_FORMAT_XBGR2101010, AHB_FMT_R10G10B10A2_UNORM),
    (DRM_FORMAT_ABGR16161616F, AHB_FMT_R16G16B16A16_FLOAT),
    (DRM_FORMAT_NV12, AHB_FMT_Y8CB8CR8_420),
    (DRM_FORMAT_P010, AHB_FMT_YCBCR_P010),
];

fn probe_usage(check: IsSupportedFn, ahb_format: u32, usage: u64) -> bool {
    let desc = ndk_sys::AHardwareBuffer_Desc {
        width: 64,
        height: 64,
        layers: 1,
        format: ahb_format,
        usage,
        stride: 0,
        rfu0: 0,
        rfu1: 0,
    };
    // SAFETY: `check` is resolved from `libandroid.so` (`AHardwareBuffer_isSupported`, API 29+).
    unsafe { check(&desc) != 0 }
}

/// Probes Android hardware format support for Wayland `zwp_linux_dmabuf_v1`.
/// Uses `AHardwareBuffer_isSupported` on API 29+ via `dlsym` and falls back to the
/// conservative baseline set on API 26–28.
pub fn probe_dmabuf_formats() -> DmabufFormatSet {
    // SAFETY: `dlsym(RTLD_DEFAULT, ...)` probes the optional API 29+ symbol safely on API 26+.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"AHardwareBuffer_isSupported".as_ptr()) };
    if sym.is_null() {
        let set = DmabufFormatSet::conservative_api26();
        info!(
            "dmabuf format probe: AHardwareBuffer_isSupported unavailable (API < 29); using baseline ({} formats)",
            set.linear_formats.len()
        );
        return set;
    }
    // SAFETY: `AHardwareBuffer_isSupported` has exact C ABI `int(const AHardwareBuffer_Desc*)`.
    let check: IsSupportedFn = unsafe { std::mem::transmute(sym) };

    let mut scanout = Vec::with_capacity(CANDIDATES.len());
    let mut linear = Vec::with_capacity(CANDIDATES.len());
    let scanout_usage = AHB_USAGE_GPU_SAMPLED_IMAGE | AHB_USAGE_COMPOSER_OVERLAY;

    for &(fourcc, ahb_fmt) in CANDIDATES {
        let is_core = CORE_8BIT_DMABUF_FORMATS.contains(&fourcc);
        let ok_scanout = probe_usage(check, ahb_fmt, scanout_usage);
        let ok_sampled = ok_scanout || probe_usage(check, ahb_fmt, AHB_USAGE_GPU_SAMPLED_IMAGE);
        if ok_scanout || is_core {
            scanout.push(fourcc);
        }
        if ok_sampled || is_core {
            linear.push(fourcc);
        }
    }

    let fmt_names = |list: &[u32]| -> String {
        list.iter()
            .map(|&f| {
                let b = f.to_le_bytes();
                String::from_utf8_lossy(&b).into_owned()
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    info!(
        "dmabuf format probe: scanout=[{}] linear=[{}]",
        fmt_names(&scanout),
        fmt_names(&linear)
    );
    DmabufFormatSet {
        scanout_formats: scanout,
        linear_formats: linear,
    }
}
