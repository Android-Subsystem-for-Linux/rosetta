//! Single-source DRM FourCC <-> Android/gfxstream format specification table for `asl-egl`.

use crate::bridge::sys;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FormatSpec {
    pub drm_fourcc: u32,
    pub canonical_ahb_drm: u32,
    pub ahb_format: Option<u32>,
    pub plane0_bpp: i32,
    pub is_yuv: bool,
}

const FORMAT_SPECS: [FormatSpec; 9] = [
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_RGBA,
        canonical_ahb_drm: sys::ASL_DRM_RGBA,
        ahb_format: Some(sys::ASL_AHB_RGBA),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_XBGR,
        canonical_ahb_drm: sys::ASL_DRM_RGBA,
        ahb_format: Some(sys::ASL_AHB_RGBA),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_BGRA,
        canonical_ahb_drm: sys::ASL_DRM_BGRA,
        ahb_format: Some(sys::ASL_AHB_BGRA),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_XRGB,
        canonical_ahb_drm: sys::ASL_DRM_BGRA,
        ahb_format: Some(sys::ASL_AHB_BGRA),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_ABGR2101010,
        canonical_ahb_drm: sys::ASL_DRM_ABGR2101010,
        ahb_format: Some(sys::ASL_AHB_RGBA1010102),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_XBGR2101010,
        canonical_ahb_drm: sys::ASL_DRM_ABGR2101010,
        ahb_format: Some(sys::ASL_AHB_RGBA1010102),
        plane0_bpp: 4,
        is_yuv: false,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_ABGR16161616F,
        canonical_ahb_drm: sys::ASL_DRM_ABGR16161616F,
        ahb_format: Some(sys::ASL_AHB_RGBA16F),
        plane0_bpp: 8,
        is_yuv: false,
    },
    // EmulatedAHardwareBuffer maps NV12 to HAL_PIXEL_FORMAT_YCBCR_420_888; for external v4l2
    // frames (both NV12 and 10-bit P010), the host resolver binds the real MediaCodec AHB.
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_NV12,
        canonical_ahb_drm: sys::ASL_DRM_NV12,
        ahb_format: None,
        plane0_bpp: 1,
        is_yuv: true,
    },
    FormatSpec {
        drm_fourcc: sys::ASL_DRM_P010,
        canonical_ahb_drm: sys::ASL_DRM_NV12,
        ahb_format: None,
        plane0_bpp: 2,
        is_yuv: true,
    },
];

pub(crate) const SUPPORTED_DMABUF_FORMATS: [u32; 9] = [
    FORMAT_SPECS[0].drm_fourcc,
    FORMAT_SPECS[1].drm_fourcc,
    FORMAT_SPECS[2].drm_fourcc,
    FORMAT_SPECS[3].drm_fourcc,
    FORMAT_SPECS[4].drm_fourcc,
    FORMAT_SPECS[5].drm_fourcc,
    FORMAT_SPECS[6].drm_fourcc,
    FORMAT_SPECS[7].drm_fourcc,
    FORMAT_SPECS[8].drm_fourcc,
];

pub(crate) fn find_format(fourcc: u32) -> Option<&'static FormatSpec> {
    FORMAT_SPECS.iter().find(|spec| spec.drm_fourcc == fourcc)
}
