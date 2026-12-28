//! DRM pixel format constants, rectangles, and OpenGL ES / Vulkan capability helpers shared
//! across host tests and Android runtime.

pub use asl_abi_kms::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XRGB8888, fourcc,
};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl PixelRect {
    /// Returns the minimal bounding rectangle covering both `self` and `other`.
    pub fn union(self, other: Self) -> Self {
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self
            .x
            .saturating_add(self.width)
            .max(other.x.saturating_add(other.width));
        let max_y = self
            .y
            .saturating_add(self.height)
            .max(other.y.saturating_add(other.height));
        Self {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }
}

/// Parses an OpenGL ES version string such as "OpenGL ES 3.2 V@0530.0" into (major, minor).
pub fn parse_gles_version(version: &str) -> Option<(u32, u32)> {
    let rest = version.strip_prefix("OpenGL ES ")?;
    let token = rest.split_whitespace().next()?;
    let (maj, min) = token.split_once('.')?;
    let major = maj.parse::<u32>().ok()?;
    let minor_digits: String = min.chars().take_while(char::is_ascii_digit).collect();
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

/// Validates whether a hardware Vulkan physical device meets Mesa 27.0 Zink's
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VulkanExternalMemoryMode {
    AndroidAhb,
    DmaBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VulkanExternalMemoryCapabilities {
    pub supports_ahb: bool,
    pub supports_dmabuf: bool,
}

pub const REQUIRED_HOST_VULKAN_COMMON_EXTENSIONS: [&str; 3] = [
    "VK_KHR_dedicated_allocation",
    "VK_KHR_get_memory_requirements2",
    "VK_KHR_external_memory",
];

pub const REQUIRED_HOST_VULKAN_AHB_EXTENSIONS: [&str; 2] = [
    "VK_ANDROID_external_memory_android_hardware_buffer",
    "VK_EXT_queue_family_foreign",
];

pub const REQUIRED_HOST_VULKAN_DMABUF_EXTENSIONS: [&str; 2] = [
    "VK_KHR_external_memory_fd",
    "VK_EXT_external_memory_dma_buf",
];

pub fn format_vk_api_version(version: u32) -> String {
    let major = (version >> 22) & 0x7f;
    let minor = (version >> 12) & 0x3ff;
    let patch = version & 0xfff;
    format!("{major}.{minor}.{patch}")
}

/// Validates whether an enumerated Vulkan physical device qualifies as a real hardware GPU
/// suitable for gfxstream Vulkan acceleration (zero software fallback), returning its
/// advertised external-memory extension capabilities.
pub fn validate_hardware_vulkan_device(
    device_type: u32,
    device_name: &str,
    api_version: u32,
    has_graphics_queue: bool,
    extensions: &[&str],
) -> Result<VulkanExternalMemoryCapabilities, String> {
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
    for req in REQUIRED_HOST_VULKAN_COMMON_EXTENSIONS {
        if !extensions.contains(&req) {
            return Err(format!(
                "missing required Vulkan extension '{req}' on '{device_name}'"
            ));
        }
    }
    let supports_ahb = REQUIRED_HOST_VULKAN_AHB_EXTENSIONS
        .iter()
        .all(|ext| extensions.contains(ext));
    let supports_dmabuf = REQUIRED_HOST_VULKAN_DMABUF_EXTENSIONS
        .iter()
        .all(|ext| extensions.contains(ext));
    if !supports_ahb && !supports_dmabuf {
        return Err(format!(
            "missing external memory extensions on '{device_name}': need ({}) or ({})",
            REQUIRED_HOST_VULKAN_AHB_EXTENSIONS.join(", "),
            REQUIRED_HOST_VULKAN_DMABUF_EXTENSIONS.join(", ")
        ));
    }
    Ok(VulkanExternalMemoryCapabilities {
        supports_ahb,
        supports_dmabuf,
    })
}

/// Picks the host Vulkan external-memory transport based on extension and runtime probe results.
pub fn select_external_memory_mode(
    caps: VulkanExternalMemoryCapabilities,
    ahb_import_ok: bool,
    dmabuf_export_ok: bool,
) -> Result<VulkanExternalMemoryMode, String> {
    if caps.supports_ahb && ahb_import_ok {
        return Ok(VulkanExternalMemoryMode::AndroidAhb);
    }
    if caps.supports_dmabuf && dmabuf_export_ok {
        return Ok(VulkanExternalMemoryMode::DmaBuf);
    }
    Err(format!(
        "no usable external memory transport (ahb_ext={}, ahb_probe_ok={ahb_import_ok}, dmabuf_ext={}, dmabuf_probe_ok={dmabuf_export_ok})",
        caps.supports_ahb, caps.supports_dmabuf
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_rect_union_merges_bounds() {
        let a = PixelRect {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
        };
        let b = PixelRect {
            x: 5,
            y: 50,
            width: 50,
            height: 25,
        };
        assert_eq!(
            a.union(b),
            PixelRect {
                x: 5,
                y: 20,
                width: 50,
                height: 55,
            }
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
        let ahb_exts = [
            "VK_KHR_dedicated_allocation",
            "VK_KHR_get_memory_requirements2",
            "VK_KHR_external_memory",
            "VK_ANDROID_external_memory_android_hardware_buffer",
            "VK_EXT_queue_family_foreign",
        ];
        let dmabuf_exts = [
            "VK_KHR_dedicated_allocation",
            "VK_KHR_get_memory_requirements2",
            "VK_KHR_external_memory",
            "VK_KHR_external_memory_fd",
            "VK_EXT_external_memory_dma_buf",
        ];
        let both_exts = [
            "VK_KHR_dedicated_allocation",
            "VK_KHR_get_memory_requirements2",
            "VK_KHR_external_memory",
            "VK_ANDROID_external_memory_android_hardware_buffer",
            "VK_EXT_queue_family_foreign",
            "VK_KHR_external_memory_fd",
            "VK_EXT_external_memory_dma_buf",
        ];
        assert_eq!(
            format_vk_api_version((1 << 22) | (1 << 12) | 128),
            "1.1.128"
        );
        assert_eq!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Adreno (TM) 619",
                (1 << 22) | (1 << 12) | 128,
                true,
                &ahb_exts,
            ),
            Ok(VulkanExternalMemoryCapabilities {
                supports_ahb: true,
                supports_dmabuf: false,
            })
        );
        assert_eq!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Generic GPU",
                (1 << 22) | (3 << 12),
                true,
                &dmabuf_exts,
            ),
            Ok(VulkanExternalMemoryCapabilities {
                supports_ahb: false,
                supports_dmabuf: true,
            })
        );
        let both_caps = validate_hardware_vulkan_device(
            VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
            "Generic GPU",
            (1 << 22) | (3 << 12),
            true,
            &both_exts,
        )
        .expect("both AHB and DmaBuf supported");
        assert_eq!(
            select_external_memory_mode(both_caps, true, true),
            Ok(VulkanExternalMemoryMode::AndroidAhb)
        );
        assert_eq!(
            select_external_memory_mode(both_caps, false, true),
            Ok(VulkanExternalMemoryMode::DmaBuf)
        );
        assert_eq!(
            select_external_memory_mode(
                VulkanExternalMemoryCapabilities {
                    supports_ahb: false,
                    supports_dmabuf: true,
                },
                false,
                true,
            ),
            Ok(VulkanExternalMemoryMode::DmaBuf)
        );
        assert!(select_external_memory_mode(both_caps, false, false).is_err());
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_CPU,
                "SwiftShader Device (Subzero)",
                (1 << 22) | (3 << 12),
                true,
                &ahb_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "lavapipe",
                (1 << 22) | (3 << 12),
                true,
                &ahb_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Adreno (TM) 512",
                1 << 22,
                true,
                &ahb_exts,
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Generic GPU",
                VK_API_VERSION_1_1,
                true,
                &ahb_exts[..2],
            )
            .is_err()
        );
        assert!(
            validate_hardware_vulkan_device(
                VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
                "Generic GPU",
                VK_API_VERSION_1_1,
                true,
                &ahb_exts[..3],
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
