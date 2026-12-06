//! Pixel format conversion (`wl_shm::Format` <-> DRM fourcc), NEON-friendly 32bpp packing,
//! and OpenGL ES capability string helpers shared across host tests and Android runtime.

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
pub const DRM_FORMAT_XBGR2101010: u32 = fourcc(b'X', b'B', b'3', b'0');
pub const DRM_FORMAT_ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');
pub const DRM_FORMAT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
pub const DRM_FORMAT_P010: u32 = fourcc(b'P', b'0', b'1', b'0');

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

// Wayland `wl_shm::Format` enum discriminants: ARGB8888=0 and XRGB8888=1 differ from DRM fourcc.
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;
pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

pub const CORE_8BIT_DMABUF_FORMATS: [u32; 4] = [
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
];

pub const ALL_DMABUF_FORMATS: [u32; 9] = [
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
    DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_ABGR16161616F,
    DRM_FORMAT_NV12,
    DRM_FORMAT_P010,
];

/// Hardware-probed DMA-BUF format set driving `zwp_linux_dmabuf_v1` v3 modifiers and
/// v4 feedback tranches (Tranche 0 = tiled/compressed scanout, Tranche 1 = linear fallback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmabufFormatSet {
    pub scanout_formats: Vec<u32>,
    pub linear_formats: Vec<u32>,
}

impl Default for DmabufFormatSet {
    fn default() -> Self {
        Self {
            scanout_formats: ALL_DMABUF_FORMATS.to_vec(),
            linear_formats: ALL_DMABUF_FORMATS.to_vec(),
        }
    }
}

impl DmabufFormatSet {
    pub fn conservative_api26() -> Self {
        let fmts = vec![
            DRM_FORMAT_ABGR8888,
            DRM_FORMAT_XBGR8888,
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_NV12,
        ];
        Self {
            scanout_formats: fmts.clone(),
            linear_formats: fmts,
        }
    }

    pub fn is_supported(&self, fourcc: u32) -> bool {
        self.scanout_formats.contains(&fourcc) || self.linear_formats.contains(&fourcc)
    }

    pub fn all_unique_formats(&self) -> Vec<u32> {
        let mut out = self.scanout_formats.clone();
        for &f in &self.linear_formats {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        out
    }
}

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// Converts a Wayland `wl_shm::Format` wire value into its corresponding DRM fourcc.
pub fn wl_shm_format_to_drm(raw: u32) -> Option<u32> {
    match raw {
        WL_SHM_FORMAT_ARGB8888 => Some(DRM_FORMAT_ARGB8888),
        WL_SHM_FORMAT_XRGB8888 => Some(DRM_FORMAT_XRGB8888),
        DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Some(raw),
        _ => None,
    }
}

pub fn is_bgra_fourcc(drm_fourcc: u32) -> bool {
    drm_fourcc == DRM_FORMAT_ARGB8888 || drm_fourcc == DRM_FORMAT_XRGB8888
}

pub fn is_opaque_fourcc(drm_fourcc: u32) -> bool {
    matches!(
        drm_fourcc,
        DRM_FORMAT_XRGB8888
            | DRM_FORMAT_XBGR8888
            | DRM_FORMAT_XBGR2101010
            | DRM_FORMAT_NV12
            | DRM_FORMAT_P010
    )
}

pub fn is_supported_fourcc(drm_fourcc: u32) -> bool {
    matches!(
        drm_fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
    )
}

pub fn dmabuf_max_planes(drm_fourcc: u32) -> usize {
    match drm_fourcc {
        DRM_FORMAT_NV12 | DRM_FORMAT_P010 => 2,
        _ => 1,
    }
}

pub fn dmabuf_plane0_min_stride(drm_fourcc: u32, width: u32) -> Option<u32> {
    match drm_fourcc {
        DRM_FORMAT_ABGR16161616F => width.checked_mul(8),
        DRM_FORMAT_NV12 => Some(width),
        DRM_FORMAT_P010 => width.checked_mul(2),
        DRM_FORMAT_ABGR8888
        | DRM_FORMAT_XBGR8888
        | DRM_FORMAT_ARGB8888
        | DRM_FORMAT_XRGB8888
        | DRM_FORMAT_ABGR2101010
        | DRM_FORMAT_XBGR2101010 => width.checked_mul(4),
        _ => None,
    }
}

/// Maps a DRM fourcc to `(upload_fourcc, swizzle_rb)` accepted by gfxstream's GLES backend.
/// When `bgra_supported` is false (Android GLES), BGRA formats swizzle to RGBA8 byte order.
pub fn upload_fourcc(drm_fourcc: u32, bgra_supported: bool) -> Option<(u32, bool)> {
    if !is_supported_fourcc(drm_fourcc) {
        return None;
    }
    if is_bgra_fourcc(drm_fourcc) && !bgra_supported {
        let target = if drm_fourcc == DRM_FORMAT_XRGB8888 {
            DRM_FORMAT_XBGR8888
        } else {
            DRM_FORMAT_ABGR8888
        };
        Some((target, true))
    } else {
        Some((drm_fourcc, false))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Packs a strided 32bpp sub-rectangle into tightly packed rows, optionally swizzling BGRA -> RGBA
/// and forcing opaque alpha (`0xFF`) for XRGB/XBGR surfaces.
pub fn pack_rect_32bpp(
    src: &[u8],
    src_stride: usize,
    rect: PixelRect,
    swizzle_rb: bool,
    force_opaque: bool,
    dst: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let row_bytes = rect.width.checked_mul(4).ok_or("row byte overflow")?;
    let x_bytes = rect.x.checked_mul(4).ok_or("x offset overflow")?;
    if x_bytes
        .checked_add(row_bytes)
        .is_none_or(|end| end > src_stride)
    {
        return Err("sub-rect exceeds stride");
    }
    let last_row = rect.y.checked_add(rect.height).ok_or("y height overflow")?;
    let required = last_row
        .checked_mul(src_stride)
        .ok_or("buffer size overflow")?;
    if required > src.len() {
        return Err("sub-rect exceeds shared buffer size");
    }

    let total_bytes = row_bytes
        .checked_mul(rect.height)
        .ok_or("packed size overflow")?;
    dst.resize(total_bytes, 0);

    match (swizzle_rb, force_opaque) {
        (true, true) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 0xff;
                }
            }
        }
        (true, false) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = s[3];
                }
            }
        }
        (false, true) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (s, d) in s_line
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(d_line.as_chunks_mut::<4>().0.iter_mut())
                {
                    d[0] = s[0];
                    d[1] = s[1];
                    d[2] = s[2];
                    d[3] = 0xff;
                }
            }
        }
        (false, false) => {
            for (row_idx, row) in (rect.y..last_row).enumerate() {
                let start = row * src_stride + x_bytes;
                let s_line = &src[start..start + row_bytes];
                let d_line = &mut dst[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                d_line.copy_from_slice(s_line);
            }
        }
    }
    Ok(())
}

/// Parses an OpenGL ES version string such as "OpenGL ES 3.2 V@0530.0" into (major, minor).
pub fn parse_gles_version(version: &str) -> Option<(u32, u32)> {
    let rest = version.strip_prefix("OpenGL ES ")?;
    let token = rest.split_whitespace().next()?;
    let (maj, min) = token.split_once('.')?;
    let major = maj.parse::<u32>().ok()?;
    let minor_digits: String = min.chars().take_while(|c| c.is_ascii_digit()).collect();
    let minor = minor_digits.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Returns true if a GL/Vulkan renderer or device name belongs to a known software rasterizer.
pub fn is_software_renderer(renderer: &str) -> bool {
    let lower = renderer.to_ascii_lowercase();
    lower.contains("swiftshader")
        || lower.contains("llvmpipe")
        || lower.contains("softpipe")
        || lower.contains("lavapipe")
}

pub const VK_API_VERSION_1_1: u32 = (1 << 22) | (1 << 12);
pub const VK_API_VERSION_1_2: u32 = (1 << 22) | (2 << 12);
pub const VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: u32 = 1;
pub const VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: u32 = 2;
pub const VK_PHYSICAL_DEVICE_TYPE_CPU: u32 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VulkanZinkFeatures {
    pub logic_op: bool,
    pub null_descriptor: bool,
    pub timeline_semaphore: bool,
    pub scalar_block_layout: bool,
}

/// Validates whether a hardware Vulkan physical device meets Mesa 26.3 Zink's
/// runtime requirements for desktop OpenGL acceleration over Vulkan.
pub fn validate_zink_capable(
    api_version: u32,
    extensions: &[&str],
    features: VulkanZinkFeatures,
) -> Result<(), String> {
    let mut missing = Vec::new();
    if api_version < VK_API_VERSION_1_1 {
        missing.push("Vulkan >= 1.1");
    }
    let has_robustness2 =
        extensions.contains(&"VK_EXT_robustness2") || extensions.contains(&"VK_KHR_robustness2");
    if !has_robustness2 || !features.null_descriptor {
        missing.push("VK_EXT_robustness2(nullDescriptor)");
    }
    let has_timeline =
        api_version >= VK_API_VERSION_1_2 || extensions.contains(&"VK_KHR_timeline_semaphore");
    if !has_timeline || !features.timeline_semaphore {
        missing.push("VK_KHR_timeline_semaphore(timelineSemaphore)");
    }
    let has_scalar =
        api_version >= VK_API_VERSION_1_2 || extensions.contains(&"VK_EXT_scalar_block_layout");
    if !has_scalar || !features.scalar_block_layout {
        missing.push("VK_EXT_scalar_block_layout(scalarBlockLayout)");
    }
    let has_rp2 =
        api_version >= VK_API_VERSION_1_2 || extensions.contains(&"VK_KHR_create_renderpass2");
    if !has_rp2 {
        missing.push("VK_KHR_create_renderpass2");
    }
    if !extensions.contains(&"VK_EXT_transform_feedback") {
        missing.push("VK_EXT_transform_feedback");
    }
    if !features.logic_op {
        missing.push("VkPhysicalDeviceFeatures.logicOp");
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("missing {}", missing.join(", ")))
    }
}

pub const REQUIRED_HOST_VULKAN_EXTENSIONS: [&str; 5] = [
    "VK_ANDROID_external_memory_android_hardware_buffer",
    "VK_KHR_dedicated_allocation",
    "VK_KHR_get_memory_requirements2",
    "VK_KHR_external_memory",
    "VK_EXT_queue_family_foreign",
];

pub fn format_vk_api_version(version: u32) -> String {
    let major = (version >> 22) & 0x7f;
    let minor = (version >> 12) & 0x3ff;
    let patch = version & 0xfff;
    format!("{major}.{minor}.{patch}")
}

/// Validates whether an enumerated Vulkan physical device qualifies as a real hardware GPU
/// suitable for gfxstream Vulkan acceleration (zero software fallback).
pub fn validate_hardware_vulkan_device(
    device_type: u32,
    device_name: &str,
    api_version: u32,
    has_graphics_queue: bool,
    extensions: &[&str],
) -> Result<(), String> {
    if device_type == VK_PHYSICAL_DEVICE_TYPE_CPU || is_software_renderer(device_name) {
        return Err(format!(
            "software Vulkan device rejected: '{device_name}' (type={device_type})"
        ));
    }
    if device_type != VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
        && device_type != VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
    {
        return Err(format!(
            "non-hardware Vulkan device type={device_type} rejected: '{device_name}'"
        ));
    }
    if api_version < VK_API_VERSION_1_1 {
        return Err(format!(
            "Vulkan API {} < 1.1 on '{device_name}'",
            format_vk_api_version(api_version)
        ));
    }
    if !has_graphics_queue {
        return Err(format!("no VK_QUEUE_GRAPHICS_BIT queue on '{device_name}'"));
    }
    for req in REQUIRED_HOST_VULKAN_EXTENSIONS {
        if !extensions.contains(&req) {
            return Err(format!(
                "missing required Vulkan extension '{req}' on '{device_name}'"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wl_shm_format_maps_core_enums_and_fourccs() {
        assert_eq!(wl_shm_format_to_drm(0), Some(DRM_FORMAT_ARGB8888));
        assert_eq!(wl_shm_format_to_drm(1), Some(DRM_FORMAT_XRGB8888));
        assert_eq!(
            wl_shm_format_to_drm(DRM_FORMAT_ABGR8888),
            Some(DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            wl_shm_format_to_drm(DRM_FORMAT_XBGR8888),
            Some(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(wl_shm_format_to_drm(0xdead_beef), None);
    }

    #[test]
    fn pack_rect_swizzles_bgra_to_rgba_and_forces_opaque() {
        let src = [
            10, 20, 30, 40, 50, 60, 70, 80, // row 0
            1, 2, 3, 4, 5, 6, 7, 8, // row 1
        ];
        let mut out = Vec::new();
        let rect = PixelRect {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        pack_rect_32bpp(&src, 8, rect, true, false, &mut out).expect("swizzle");
        assert_eq!(out, [70, 60, 50, 80, 7, 6, 5, 8]);

        pack_rect_32bpp(&src, 8, rect, true, true, &mut out).expect("swizzle+opaque");
        assert_eq!(out, [70, 60, 50, 0xff, 7, 6, 5, 0xff]);

        assert!(
            pack_rect_32bpp(
                &src,
                8,
                PixelRect {
                    x: 2,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                false,
                false,
                &mut out,
            )
            .is_err()
        );
    }

    #[test]
    fn parse_gles_version_and_software_renderer_checks() {
        assert_eq!(parse_gles_version("OpenGL ES 3.2 V@0615.0"), Some((3, 2)));
        assert_eq!(parse_gles_version("4.6.0 NVIDIA"), None);
        assert!(is_software_renderer("Google SwiftShader"));
        assert!(!is_software_renderer("Adreno (TM) 619"));
    }

    #[test]
    fn hardware_vulkan_validation_rejects_software_and_missing_extensions() {
        let full_exts = REQUIRED_HOST_VULKAN_EXTENSIONS;
        assert_eq!(
            format_vk_api_version((1 << 22) | (1 << 12) | 128),
            "1.1.128"
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Adreno (TM) 619",
                (1 << 22) | (1 << 12) | 128,
                true,
                &full_exts,
            )
            .is_ok()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_CPU,
                "SwiftShader Device (Subzero)",
                (1 << 22) | (3 << 12),
                true,
                &full_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "lavapipe",
                (1 << 22) | (3 << 12),
                true,
                &full_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Adreno (TM) 512",
                1 << 22,
                true,
                &full_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Adreno (TM) 619",
                VK_API_VERSION_1_1,
                true,
                &full_exts[..4],
            )
            .is_err()
        );
    }

    #[test]
    fn zink_capability_validation_enforces_hard_and_gl_baseline_requirements() {
        let vk13_exts = ["VK_EXT_robustness2", "VK_EXT_transform_feedback"];
        let full_feats = VulkanZinkFeatures {
            logic_op: true,
            null_descriptor: true,
            timeline_semaphore: true,
            scalar_block_layout: true,
        };
        assert!(validate_zink_capable((1 << 22) | (3 << 12), &vk13_exts, full_feats).is_ok());

        // Adreno 619 (Vulkan 1.1.128) lacks robustness2, timeline_semaphore, and transform_feedback.
        let adreno619_exts = ["VK_KHR_create_renderpass2", "VK_EXT_scalar_block_layout"];
        let adreno619_feats = VulkanZinkFeatures {
            logic_op: true,
            null_descriptor: false,
            timeline_semaphore: false,
            scalar_block_layout: true,
        };
        let err = validate_zink_capable(VK_API_VERSION_1_1 | 128, &adreno619_exts, adreno619_feats)
            .expect_err("Adreno 619 1.1.128 must fall back to MobileGlues");
        assert!(err.contains("nullDescriptor"));
        assert!(err.contains("timelineSemaphore"));
        assert!(err.contains("VK_EXT_transform_feedback"));
    }
}
