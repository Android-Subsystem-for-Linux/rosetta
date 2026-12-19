//! Minimal Linux DRM + virtio-gpu UAPI bindings for `libasl.graphics.gbm.so`.

use std::mem::size_of;

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const GBM_BO_FORMAT_XRGB8888: u32 = 0;
pub const GBM_BO_FORMAT_ARGB8888: u32 = 1;

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
pub const DRM_FORMAT_XBGR2101010: u32 = fourcc(b'X', b'B', b'3', b'0');
pub const DRM_FORMAT_ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');
pub const DRM_FORMAT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
pub const DRM_FORMAT_P010: u32 = fourcc(b'P', b'0', b'1', b'0');

pub const VIRGL_FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const VIRGL_FORMAT_B8G8R8X8_UNORM: u32 = 2;
pub const VIRGL_FORMAT_R10G10B10A2_UNORM: u32 = 8;
pub const VIRGL_FORMAT_R8G8B8A8_UNORM: u32 = 67;
pub const VIRGL_FORMAT_R16G16B16A16_FLOAT: u32 = 94;
pub const VIRGL_FORMAT_R8G8B8X8_UNORM: u32 = 134;
pub const VIRGL_FORMAT_NV12: u32 = 166;
pub const VIRGL_FORMAT_P010: u32 = 314;

#[cfg(target_os = "linux")]
pub const PIPE_TEXTURE_2D: u32 = 2;
#[cfg(target_os = "linux")]
pub const VIRGL_BIND_RENDER_TARGET: u32 = 1 << 1;
#[cfg(target_os = "linux")]
pub const VIRGL_BIND_SHARED: u32 = 1 << 20;
#[cfg(target_os = "linux")]
pub const VIRGL_BIND_LINEAR: u32 = 1 << 22;

pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;

#[cfg(target_os = "linux")]
pub const DRM_CLOEXEC: u32 = libc::O_CLOEXEC as u32;
#[cfg(target_os = "linux")]
pub const DRM_RDWR: u32 = libc::O_RDWR as u32;

// Linux 64-bit DRM & virtio-gpu ioctl command numbers (matching `runtime/sentry/.../virtgpu/abi.go`).
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VERSION: libc::c_ulong = 0xc040_6400;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = 0x4008_6409;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::c_ulong = 0xc00c_642d;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_PRIME_FD_TO_HANDLE: libc::c_ulong = 0xc00c_642e;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_MAP: libc::c_ulong = 0xc010_6441;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_RESOURCE_CREATE: libc::c_ulong = 0xc038_6444;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_RESOURCE_INFO: libc::c_ulong = 0xc010_6445;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST: libc::c_ulong = 0x402c_6446;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST: libc::c_ulong = 0x402c_6447;
#[cfg(target_os = "linux")]
pub const DRM_IOCTL_VIRTGPU_WAIT: libc::c_ulong = 0xc008_6448;

#[repr(C)]
#[derive(Default)]
pub struct DrmVersion {
    pub version_major: i32,
    pub version_minor: i32,
    pub version_patchlevel: i32,
    pub _pad: u32,
    pub name_len: usize,
    pub name: *mut u8,
    pub date_len: usize,
    pub date: *mut u8,
    pub desc_len: usize,
    pub desc: *mut u8,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmGemClose {
    pub handle: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmPrimeHandle {
    pub handle: u32,
    pub flags: u32,
    pub fd: i32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpuResourceCreate {
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
    pub bo_handle: u32,
    pub res_handle: u32,
    pub size: u32,
    pub stride: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpuResourceInfo {
    pub bo_handle: u32,
    pub res_handle: u32,
    pub size: u32,
    pub blob_mem: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpuMap {
    pub offset: u64,
    pub handle: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpu3dBox {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub w: u32,
    pub h: u32,
    pub d: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpuTransfer {
    pub bo_handle: u32,
    pub box_: DrmVirtgpu3dBox,
    pub level: u32,
    pub offset: u32,
    pub stride: u32,
    pub layer_stride: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct DrmVirtgpuWait {
    pub handle: u32,
    pub flags: u32,
}

const _: () = {
    assert!(size_of::<DrmVersion>() == 64);
    assert!(size_of::<DrmGemClose>() == 8);
    assert!(size_of::<DrmPrimeHandle>() == 12);
    assert!(size_of::<DrmVirtgpuResourceCreate>() == 56);
    assert!(size_of::<DrmVirtgpuResourceInfo>() == 16);
    assert!(size_of::<DrmVirtgpuMap>() == 16);
    assert!(size_of::<DrmVirtgpuTransfer>() == 44);
    assert!(size_of::<DrmVirtgpuWait>() == 8);
};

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

#[cfg(target_os = "linux")]
pub unsafe fn ioctl_retry<T>(fd: libc::c_int, req: libc::c_ulong, arg: &mut T) -> libc::c_int {
    loop {
        // SAFETY: caller ensures `fd` is a valid DRM FD and `arg` matches `req`'s UAPI layout.
        let rc = unsafe { libc::ioctl(fd, req as _, arg as *mut T) };
        if rc == 0 {
            return 0;
        }
        // SAFETY: `__errno_location` returns thread-local errno pointer on Linux.
        let err = unsafe { *libc::__errno_location() };
        if err != libc::EINTR && err != libc::EAGAIN {
            return -1;
        }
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
