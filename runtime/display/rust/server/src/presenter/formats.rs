//! Hardware `HardwareBuffer::is_supported` (NDK API 29+) probing for `zwp_linux_dmabuf_v1`
//! format and scanout/linear tranche advertisement.

use log::info;
use ndk::hardware_buffer::{HardwareBuffer, HardwareBufferDesc, HardwareBufferUsage};
use ndk::hardware_buffer_format::HardwareBufferFormat;

use crate::pixel::{
    CORE_8BIT_DMABUF_FORMATS, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DmabufFormatSet,
};

fn candidates() -> [(u32, HardwareBufferFormat); 9] {
    [
        (DRM_FORMAT_ABGR8888, HardwareBufferFormat::R8G8B8A8_UNORM),
        (DRM_FORMAT_XBGR8888, HardwareBufferFormat::R8G8B8X8_UNORM),
        // Non-blob ARGB8888/XRGB8888 ColorBuffers are backed by standard NDK
        // R8G8B8A8_UNORM AHBs in gfxstream host for Tier 1 HWC scanout.
        (DRM_FORMAT_ARGB8888, HardwareBufferFormat::R8G8B8A8_UNORM),
        (DRM_FORMAT_XRGB8888, HardwareBufferFormat::R8G8B8X8_UNORM),
        (
            DRM_FORMAT_ABGR2101010,
            HardwareBufferFormat::R10G10B10A2_UNORM,
        ),
        (
            DRM_FORMAT_XBGR2101010,
            HardwareBufferFormat::R10G10B10A2_UNORM,
        ),
        (
            DRM_FORMAT_ABGR16161616F,
            HardwareBufferFormat::R16G16B16A16_FLOAT,
        ),
        (DRM_FORMAT_NV12, HardwareBufferFormat::Y8Cb8Cr8_420),
        (DRM_FORMAT_P010, HardwareBufferFormat::YCbCr_P010),
    ]
}

fn probe_usage(format: HardwareBufferFormat, usage: HardwareBufferUsage) -> bool {
    HardwareBuffer::is_supported(HardwareBufferDesc {
        width: 64,
        height: 64,
        layers: 1,
        format,
        usage,
        stride: 0,
    })
}

/// Probes Android hardware format support for Wayland `zwp_linux_dmabuf_v1` via
/// `HardwareBuffer::is_supported`.
pub fn probe_dmabuf_formats() -> DmabufFormatSet {
    let list = candidates();
    let mut scanout = Vec::with_capacity(list.len());
    let mut linear = Vec::with_capacity(list.len());
    let sampled_usage = HardwareBufferUsage::GPU_SAMPLED_IMAGE;
    let scanout_usage = sampled_usage | HardwareBufferUsage::COMPOSER_OVERLAY;

    for (fourcc, ahb_fmt) in list {
        let is_core = CORE_8BIT_DMABUF_FORMATS.contains(&fourcc);
        let ok_scanout = probe_usage(ahb_fmt, scanout_usage);
        let ok_sampled = ok_scanout || probe_usage(ahb_fmt, sampled_usage);
        if ok_scanout || is_core {
            scanout.push(fourcc);
        }
        if ok_sampled || is_core {
            linear.push(fourcc);
        }
    }

    let fmt_names = |items: &[u32]| -> String {
        items
            .iter()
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
