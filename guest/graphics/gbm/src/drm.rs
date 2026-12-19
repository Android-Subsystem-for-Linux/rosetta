//! Minimal Linux DRM + virtio-gpu UAPI bindings for `libasl.graphics.gbm.so`.

pub use asl_drm_uapi::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888,
};

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub use asl_drm_uapi::sys::{
    ASL_DRM_IOCTL_GEM_CLOSE as DRM_IOCTL_GEM_CLOSE,
    ASL_DRM_IOCTL_PRIME_FD_TO_HANDLE as DRM_IOCTL_PRIME_FD_TO_HANDLE,
    ASL_DRM_IOCTL_PRIME_HANDLE_TO_FD as DRM_IOCTL_PRIME_HANDLE_TO_FD,
    ASL_DRM_IOCTL_VERSION as DRM_IOCTL_VERSION, ASL_DRM_IOCTL_VIRTGPU_MAP as DRM_IOCTL_VIRTGPU_MAP,
    ASL_DRM_IOCTL_VIRTGPU_RESOURCE_CREATE as DRM_IOCTL_VIRTGPU_RESOURCE_CREATE,
    ASL_DRM_IOCTL_VIRTGPU_RESOURCE_INFO as DRM_IOCTL_VIRTGPU_RESOURCE_INFO,
    ASL_DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST as DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST,
    ASL_DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST as DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST,
    ASL_DRM_IOCTL_VIRTGPU_WAIT as DRM_IOCTL_VIRTGPU_WAIT, DRM_CLOEXEC, DRM_RDWR,
    drm_gem_close as DrmGemClose, drm_prime_handle as DrmPrimeHandle, drm_version as DrmVersion,
    drm_virtgpu_3d_box as DrmVirtgpu3dBox, drm_virtgpu_3d_transfer_to_host as DrmVirtgpuTransfer,
    drm_virtgpu_3d_wait as DrmVirtgpuWait, drm_virtgpu_map as DrmVirtgpuMap,
    drm_virtgpu_resource_create as DrmVirtgpuResourceCreate,
    drm_virtgpu_resource_info as DrmVirtgpuResourceInfo,
};

pub const GBM_BO_FORMAT_XRGB8888: u32 = 0;
pub const GBM_BO_FORMAT_ARGB8888: u32 = 1;

pub const VIRGL_FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const VIRGL_FORMAT_B8G8R8X8_UNORM: u32 = 2;
pub const VIRGL_FORMAT_R10G10B10A2_UNORM: u32 = 8;
pub const VIRGL_FORMAT_R8G8B8A8_UNORM: u32 = 67;
pub const VIRGL_FORMAT_R16G16B16A16_FLOAT: u32 = 94;
pub const VIRGL_FORMAT_R8G8B8X8_UNORM: u32 = 134;
pub const VIRGL_FORMAT_NV12: u32 = 166;
pub const VIRGL_FORMAT_P010: u32 = 314;

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub const PIPE_TEXTURE_2D: u32 = 2;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub const VIRGL_BIND_RENDER_TARGET: u32 = 1 << 1;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub const VIRGL_BIND_SHARED: u32 = 1 << 20;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub const VIRGL_BIND_LINEAR: u32 = 1 << 22;

pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatInfo {
    pub fourcc: u32,
    pub virgl: u32,
    pub planes: u32,
    pub bpp: u32,
    pub plane0_bytes: u32,
    pub uv_height_div: u32,
}

const FORMAT_TABLE: &[FormatInfo] = &[
    FormatInfo {
        fourcc: DRM_FORMAT_ABGR8888,
        virgl: VIRGL_FORMAT_R8G8B8A8_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_XBGR8888,
        virgl: VIRGL_FORMAT_R8G8B8X8_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_ARGB8888,
        virgl: VIRGL_FORMAT_B8G8R8A8_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_XRGB8888,
        virgl: VIRGL_FORMAT_B8G8R8X8_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_ABGR2101010,
        virgl: VIRGL_FORMAT_R10G10B10A2_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_XBGR2101010,
        virgl: VIRGL_FORMAT_R10G10B10A2_UNORM,
        planes: 1,
        bpp: 32,
        plane0_bytes: 4,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_ABGR16161616F,
        virgl: VIRGL_FORMAT_R16G16B16A16_FLOAT,
        planes: 1,
        bpp: 64,
        plane0_bytes: 8,
        uv_height_div: 0,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_NV12,
        virgl: VIRGL_FORMAT_NV12,
        planes: 2,
        bpp: 12,
        plane0_bytes: 1,
        uv_height_div: 2,
    },
    FormatInfo {
        fourcc: DRM_FORMAT_P010,
        virgl: VIRGL_FORMAT_P010,
        planes: 2,
        bpp: 24,
        plane0_bytes: 2,
        uv_height_div: 2,
    },
];

impl FormatInfo {
    pub fn total_size_for_stride(self, stride: u32, height: u32) -> Option<u32> {
        let plane0_size = stride.checked_mul(height)?;
        if self.uv_height_div == 0 {
            Some(plane0_size)
        } else {
            let uv_h = height.div_ceil(self.uv_height_div);
            let uv_size = stride.checked_mul(uv_h)?;
            plane0_size.checked_add(uv_size)
        }
    }

    pub fn stride_and_size(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let stride = width.checked_mul(self.plane0_bytes)?;
        let size = self.total_size_for_stride(stride, height)?;
        Some((stride, size))
    }

    pub fn map_byte_offset(
        self,
        stride: u32,
        bo_size: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        if width == 0 || height == 0 {
            return None;
        }
        let stride_u = stride as usize;
        let pixel_bytes = self.plane0_bytes as usize;
        let x_end = x.checked_add(width)?;
        let y_end = y.checked_add(height)?;
        let row_end_bytes = (x_end as usize).checked_mul(pixel_bytes)?;
        if row_end_bytes > stride_u {
            return None;
        }
        let start_off = (y as usize)
            .checked_mul(stride_u)?
            .checked_add((x as usize).checked_mul(pixel_bytes)?)?;
        let end_off = ((y_end - 1) as usize)
            .checked_mul(stride_u)?
            .checked_add(row_end_bytes)?;
        if end_off > bo_size as usize {
            return None;
        }
        Some(start_off)
    }
}

pub fn canonicalize_format(format: u32) -> u32 {
    match format {
        GBM_BO_FORMAT_XRGB8888 => DRM_FORMAT_XRGB8888,
        GBM_BO_FORMAT_ARGB8888 => DRM_FORMAT_ARGB8888,
        other => other,
    }
}

pub fn format_info(format: u32) -> Option<FormatInfo> {
    let canon = canonicalize_format(format);
    FORMAT_TABLE.iter().copied().find(|f| f.fourcc == canon)
}

pub fn modifier_supported(modifier: u64) -> bool {
    modifier == DRM_FORMAT_MOD_LINEAR || modifier == DRM_FORMAT_MOD_INVALID
}

/// Selects linear layout only when explicitly requested via `GBM_BO_USE_LINEAR` or when the
/// caller provides an explicit modifier list containing only `DRM_FORMAT_MOD_LINEAR`.
/// Otherwise returns `false` so host Vulkan/AHB can allocate tiled/compressed (UBWC/AFBC) buffers.
pub fn select_linear_layout(flags: u32, modifiers: Option<&[u64]>) -> bool {
    if (flags & GBM_BO_USE_LINEAR) != 0 {
        return true;
    }
    match modifiers {
        Some(mods) if !mods.is_empty() => {
            !mods.contains(&DRM_FORMAT_MOD_INVALID) && mods.contains(&DRM_FORMAT_MOD_LINEAR)
        }
        _ => false,
    }
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub unsafe fn ioctl_retry<T>(fd: libc::c_int, req: libc::c_ulong, arg: &mut T) -> libc::c_int {
    // SAFETY: caller ensures `fd` is a valid DRM FD and `arg` matches `req`'s UAPI layout.
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    // SAFETY: forwards validated DRM FD and UAPI struct to `asl_drm_uapi::ioctl_retry`.
    match unsafe { asl_drm_uapi::ioctl_retry(borrowed, req, arg, true) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stride_size_map_offset_and_linear_layout_selection() {
        let abgr = format_info(DRM_FORMAT_ABGR8888).unwrap();
        let f16 = format_info(DRM_FORMAT_ABGR16161616F).unwrap();
        let nv12 = format_info(DRM_FORMAT_NV12).unwrap();
        let p010 = format_info(DRM_FORMAT_P010).unwrap();

        assert_eq!(abgr.stride_and_size(100, 50), Some((400, 20_000)));
        assert_eq!(f16.stride_and_size(100, 50), Some((800, 40_000)));
        assert_eq!(
            nv12.stride_and_size(640, 480),
            Some((640, 640 * 480 + 640 * 240))
        );
        assert_eq!(
            p010.stride_and_size(640, 480),
            Some((1280, 1280 * 480 + 1280 * 240))
        );

        // Pixel offsets respect per-format plane0_bytes and reject out-of-bounds rectangles.
        assert_eq!(
            f16.map_byte_offset(800, 40_000, 5, 2, 10, 4),
            Some(2 * 800 + 5 * 8)
        );
        assert_eq!(
            nv12.map_byte_offset(640, 640 * 720, 100, 10, 200, 20),
            Some(10 * 640 + 100)
        );
        assert_eq!(
            p010.map_byte_offset(1280, 1280 * 720, 100, 10, 200, 20),
            Some(10 * 1280 + 200)
        );
        assert_eq!(f16.map_byte_offset(800, 1_000, 0, 0, 100, 50), None);
        assert_eq!(nv12.map_byte_offset(640, 640 * 480, 0, 479, 641, 1), None);

        assert!(!select_linear_layout(0, None));
        assert!(select_linear_layout(GBM_BO_USE_LINEAR, None));
        assert!(select_linear_layout(0, Some(&[DRM_FORMAT_MOD_LINEAR])));
        assert!(!select_linear_layout(
            0,
            Some(&[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR])
        ));
    }
}
