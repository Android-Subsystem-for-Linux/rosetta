//! Zero-staging `MAP_SHARED` NV12 frame writer targeting kernel-sealed capture `memfd` descriptors.

use std::ffi::c_void;
use std::os::fd::BorrowedFd;
use std::ptr::{NonNull, null_mut};

use rustix::fs::fstat;
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

use crate::pixel::PixelRect;
use asl_libyuv::{CropRect, YuvPlane, android420_to_nv12_ptr};

struct MunmapGuard {
    ptr: NonNull<c_void>,
    len: usize,
}

impl Drop for MunmapGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` come from a matching successful `rustix::mm::mmap`
        // call in `write_nv12_to_sealed_fd` and are unmapped exactly once here.
        let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
    }
}

/// Validates that `dst_fd` is large enough (and kernel-sealed against shrinking on Linux/Android),
/// maps `dst_fd` via `MAP_SHARED`, and writes contiguous NV12 bytes directly through a raw pointer
/// without intermediate heap staging or Rust `&mut [u8]` aliasing.
///
/// Returns `(stride_y, stride_uv, uv_offset)`.
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must uphold the source-plane readability and backing-allocation
/// preconditions of [`asl_libyuv::android420_to_nv12_ptr`] for the duration of the call, and
/// must not alias the memory backed by `dst_fd`.
pub unsafe fn write_nv12_to_sealed_fd(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: PixelRect,
    dst_fd: BorrowedFd<'_>,
) -> Result<(u32, u32, u32), String> {
    if crop.width == 0 || crop.height == 0 {
        return Err(format!("invalid empty crop {}x{}", crop.width, crop.height));
    }
    let y_size = crop
        .width
        .checked_mul(crop.height)
        .ok_or_else(|| "NV12 Y plane size overflow".to_string())?;
    let uv_w = crop.width.div_ceil(2);
    let uv_h = crop.height.div_ceil(2);
    let uv_row_bytes = uv_w
        .checked_mul(2)
        .ok_or_else(|| "NV12 UV stride overflow".to_string())?;
    let uv_size = uv_row_bytes
        .checked_mul(uv_h)
        .ok_or_else(|| "NV12 UV plane size overflow".to_string())?;
    let total = y_size
        .checked_add(uv_size)
        .ok_or_else(|| "NV12 total buffer size overflow".to_string())?;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{SealFlags, fcntl_get_seals};
        let seals = fcntl_get_seals(dst_fd)
            .map_err(|e| format!("fcntl(F_GET_SEALS) on capture fd failed: {e}"))?;
        if !seals.contains(SealFlags::SHRINK) {
            return Err(format!(
                "capture fd is not sealed against shrink (seals={seals:?}, need SHRINK)"
            ));
        }
    }

    let st = fstat(dst_fd).map_err(|e| format!("fstat on capture fd failed: {e}"))?;
    let file_size = u64::try_from(st.st_size).unwrap_or(0);
    if file_size < total as u64 {
        return Err(format!(
            "capture fd too small for NV12 {}x{}: st_size={} < total={total}",
            crop.width, crop.height, st.st_size
        ));
    }

    // SAFETY: `dst_fd` is verified to have at least `total` bytes (and `F_SEAL_SHRINK` on
    // Linux/Android prevents concurrent truncation / `SIGBUS`); the returned pointer is unmapped
    // by `MunmapGuard` before this function exits.
    let raw = unsafe {
        mmap(
            null_mut(),
            total,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::SHARED,
            dst_fd,
            0,
        )
    }
    .map_err(|e| format!("mmap capture fd ({total} bytes) failed: {e}"))?;
    let ptr = NonNull::new(raw).ok_or_else(|| "mmap capture fd returned null".to_string())?;
    let guard = MunmapGuard { ptr, len: total };

    let yuv_crop = CropRect {
        x: crop.x,
        y: crop.y,
        width: crop.width,
        height: crop.height,
    };
    // SAFETY: `guard.ptr` points to `total` valid writable `MAP_SHARED` bytes backed by the
    // shrink-sealed `dst_fd`; caller upholds source-plane preconditions and non-aliasing.
    unsafe {
        android420_to_nv12_ptr(y, u, v, yuv_crop, guard.ptr.as_ptr().cast::<u8>(), total)?;
    }

    let stride_y = u32::try_from(crop.width)
        .map_err(|_| format!("NV12 stride_y={} overflows u32", crop.width))?;
    let stride_uv = u32::try_from(uv_row_bytes)
        .map_err(|_| format!("NV12 stride_uv={uv_row_bytes} overflows u32"))?;
    let uv_offset =
        u32::try_from(y_size).map_err(|_| format!("NV12 uv_offset={y_size} overflows u32"))?;
    Ok((stride_y, stride_uv, uv_offset))
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, OwnedFd};

    use rustix::io::pread;

    use crate::pixel::PixelRect;
    use asl_libyuv::YuvPlane;

    use super::write_nv12_to_sealed_fd;

    struct TestYuvBuffers {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
        y_stride: usize,
        uv_stride: usize,
    }

    impl TestYuvBuffers {
        fn new(full_w: usize, full_h: usize) -> Self {
            let y_stride = full_w + 8;
            let uv_w = full_w / 2;
            let uv_h = full_h / 2;
            let uv_stride = uv_w + 4;
            let mut y = vec![0xeeu8; y_stride * full_h];
            for r in 0..full_h {
                for c in 0..full_w {
                    y[r * y_stride + c] = (r * full_w + c) as u8;
                }
            }
            let mut u = vec![0x11u8; uv_stride * uv_h];
            let mut v = vec![0x22u8; uv_stride * uv_h];
            for r in 0..uv_h {
                for c in 0..uv_w {
                    u[r * uv_stride + c] = (0x40 + r * 17 + c * 3) as u8;
                    v[r * uv_stride + c] = (0xa0 + r * 19 + c * 5) as u8;
                }
            }
            Self {
                y,
                u,
                v,
                y_stride,
                uv_stride,
            }
        }

        fn planes(&self) -> (YuvPlane, YuvPlane, YuvPlane) {
            (
                YuvPlane {
                    ptr: self.y.as_ptr(),
                    len: self.y.len(),
                    row_stride: self.y_stride,
                    pixel_stride: 1,
                },
                YuvPlane {
                    ptr: self.u.as_ptr(),
                    len: self.u.len(),
                    row_stride: self.uv_stride,
                    pixel_stride: 1,
                },
                YuvPlane {
                    ptr: self.v.as_ptr(),
                    len: self.v.len(),
                    row_stride: self.uv_stride,
                    pixel_stride: 1,
                },
            )
        }
    }

    fn expected_nv12(full_w: usize, crop: PixelRect) -> Vec<u8> {
        let mut out = Vec::new();
        for row in 0..crop.height {
            for col in 0..crop.width {
                out.push(((crop.y + row) * full_w + (crop.x + col)) as u8);
            }
        }
        let uv_w = crop.width.div_ceil(2);
        let uv_h = crop.height.div_ceil(2);
        for row in 0..uv_h {
            for col in 0..uv_w {
                let cx = crop.x / 2 + col;
                let cy = crop.y / 2 + row;
                out.push((0x40 + cy * 17 + cx * 3) as u8);
                out.push((0xa0 + cy * 19 + cx * 5) as u8);
            }
        }
        out
    }

    fn read_all(fd: &OwnedFd, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        let mut off = 0usize;
        while off < len {
            let n = pread(fd, &mut buf[off..], off as u64).expect("pread capture fd");
            assert!(n > 0, "unexpected EOF at offset {off}/{len}");
            off += n;
        }
        buf
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn make_memfd(size: u64, seal: bool) -> OwnedFd {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
        let flags = if seal {
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING
        } else {
            MemfdFlags::CLOEXEC
        };
        let fd = memfd_create("test-nv12", flags).expect("memfd_create");
        ftruncate(&fd, size).expect("ftruncate");
        if seal {
            fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)
                .expect("fcntl_add_seals");
        }
        fd
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn rejects_unsealed_memfd() {
        let src = TestYuvBuffers::new(24, 16);
        let (y, u, v) = src.planes();
        let crop = PixelRect {
            x: 0,
            y: 0,
            width: 24,
            height: 16,
        };
        let fd = make_memfd(4096, false);
        // SAFETY: Test YUV planes remain live for the duration of the call.
        let err = unsafe { write_nv12_to_sealed_fd(y, u, v, crop, fd.as_fd()) }
            .expect_err("unsealed memfd must be rejected");
        assert!(err.contains("SHRINK"), "unexpected error: {err}");
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn rejects_undersized_sealed_memfd() {
        let src = TestYuvBuffers::new(24, 16);
        let (y, u, v) = src.planes();
        let crop = PixelRect {
            x: 4,
            y: 2,
            width: 17,
            height: 11,
        };
        let expected_len = expected_nv12(24, crop).len();
        let fd = make_memfd((expected_len - 1) as u64, true);
        // SAFETY: Test YUV planes remain live for the duration of the call.
        let err = unsafe { write_nv12_to_sealed_fd(y, u, v, crop, fd.as_fd()) }
            .expect_err("undersized sealed memfd must be rejected");
        assert!(err.contains("st_size"), "unexpected error: {err}");
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn writes_bit_exact_nv12_for_even_and_odd_crops() {
        let src = TestYuvBuffers::new(24, 16);
        let (y, u, v) = src.planes();
        for crop in [
            PixelRect {
                x: 0,
                y: 0,
                width: 24,
                height: 16,
            },
            PixelRect {
                x: 4,
                y: 2,
                width: 17,
                height: 11,
            },
        ] {
            let expected = expected_nv12(24, crop);
            let fd = make_memfd(expected.len() as u64, true);
            // SAFETY: Test YUV planes remain live and disjoint from `fd`.
            let (sy, suv, uv_off) = unsafe { write_nv12_to_sealed_fd(y, u, v, crop, fd.as_fd()) }
                .expect("write_nv12_to_sealed_fd");
            assert_eq!(sy, crop.width as u32);
            assert_eq!(suv, (crop.width.div_ceil(2) * 2) as u32);
            assert_eq!(uv_off, (crop.width * crop.height) as u32);
            assert_eq!(read_all(&fd, expected.len()), expected);
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[test]
    fn writes_bit_exact_nv12_and_checks_size_on_unix_host() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);

        let make_tmp = |size: u64| -> OwnedFd {
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("asl-nv12-test-{}-{id}.tmp", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .expect("create temp file");
            let _ = std::fs::remove_file(&path);
            file.set_len(size).expect("set_len");
            file.into()
        };

        let src = TestYuvBuffers::new(24, 16);
        let (y, u, v) = src.planes();
        let odd_crop = PixelRect {
            x: 4,
            y: 2,
            width: 17,
            height: 11,
        };
        let odd_expected = expected_nv12(24, odd_crop);
        let too_small = make_tmp((odd_expected.len() - 1) as u64);
        // SAFETY: Test YUV planes remain live and disjoint from `too_small`.
        assert!(unsafe { write_nv12_to_sealed_fd(y, u, v, odd_crop, too_small.as_fd()) }.is_err());

        for crop in [
            PixelRect {
                x: 0,
                y: 0,
                width: 24,
                height: 16,
            },
            odd_crop,
        ] {
            let expected = expected_nv12(24, crop);
            let fd = make_tmp(expected.len() as u64);
            // SAFETY: Test YUV planes remain live and disjoint from `fd`.
            let (sy, suv, uv_off) = unsafe { write_nv12_to_sealed_fd(y, u, v, crop, fd.as_fd()) }
                .expect("write_nv12_to_sealed_fd");
            assert_eq!(sy, crop.width as u32);
            assert_eq!(suv, (crop.width.div_ceil(2) * 2) as u32);
            assert_eq!(uv_off, (crop.width * crop.height) as u32);
            assert_eq!(read_all(&fd, expected.len()), expected);
        }
    }
}
