//! Host unit tests for `nv12_fd` coded NV12 writing and bounded `CaptureMmapCache` reuse.

use std::os::fd::{AsFd, OwnedFd};

use asl_libyuv::{CropRect, YuvPlane};
use asl_media::mmap::RawMmap;
use rustix::mm::ProtFlags;

use super::{CaptureMmapCache, write_nv12_coded_to_sealed_fd};

fn make_sealed_fd(size: u64) -> OwnedFd {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
        let fd = memfd_create(
            "asl-nv12-test",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .expect("memfd_create");
        ftruncate(&fd, size).expect("ftruncate");
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW).expect("seals");
        fd
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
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
    }
}

#[test]
fn nv12_1080p_in_1088_coded_surface_keeps_chroma_aligned_at_coded_uv_offset() {
    let coded_w = 1920usize;
    let coded_h = 1088usize;
    let crop_h = 1080usize;
    let coded_total = coded_w * coded_h * 3 / 2;

    // Distinct row-tagged Y and UV planes so any 16-row (8 UV-row) shift is immediately caught.
    let mut y_src = vec![0u8; coded_w * coded_h];
    for row in 0..coded_h {
        y_src[row * coded_w..(row + 1) * coded_w].fill((row % 251) as u8);
    }
    let uv_w = coded_w / 2;
    let uv_h = coded_h / 2;
    let mut u_src = vec![0u8; uv_w * uv_h];
    let mut v_src = vec![0u8; uv_w * uv_h];
    for row in 0..uv_h {
        u_src[row * uv_w..(row + 1) * uv_w].fill(((row * 3 + 17) % 251) as u8);
        v_src[row * uv_w..(row + 1) * uv_w].fill(((row * 5 + 41) % 251) as u8);
    }

    let y_plane = YuvPlane {
        ptr: y_src.as_ptr(),
        len: y_src.len(),
        row_stride: coded_w,
        pixel_stride: 1,
    };
    let u_plane = YuvPlane {
        ptr: u_src.as_ptr(),
        len: u_src.len(),
        row_stride: uv_w,
        pixel_stride: 1,
    };
    let v_plane = YuvPlane {
        ptr: v_src.as_ptr(),
        len: v_src.len(),
        row_stride: uv_w,
        pixel_stride: 1,
    };
    let crop = CropRect {
        x: 0,
        y: 0,
        width: coded_w,
        height: crop_h,
    };

    // 1. Full coded-size capture fd (normal V4L2 ReadFrame / post-SourceChange path).
    let fd = make_sealed_fd(coded_total as u64);
    // SAFETY: `y_src`/`u_src`/`v_src` live for the call and are disjoint from `fd`.
    let layout = unsafe {
        write_nv12_coded_to_sealed_fd(
            y_plane,
            u_plane,
            v_plane,
            coded_w,
            coded_h,
            crop,
            fd.as_fd(),
        )
    }
    .expect("write coded NV12");
    assert_eq!(layout.width, 1920);
    assert_eq!(layout.height, 1088);
    assert_eq!(layout.stride_y, 1920);
    assert_eq!(layout.stride_uv, 1920);
    assert_eq!(layout.uv_offset, (1920 * 1088) as u32);
    assert!(!layout.cropped_to_origin);

    // SAFETY: Reading back from test fd after writer unmapped.
    let map = unsafe { RawMmap::map_sealed_memfd(fd.as_fd(), coded_total, ProtFlags::READ) }
        .expect("mmap coded");
    let bytes = map.as_slice();
    assert_eq!(bytes[0], 0);
    assert_eq!(bytes[1079 * coded_w], (1079 % 251) as u8);
    let uv_base = coded_w * coded_h;
    assert_eq!(bytes[uv_base], 17);
    assert_eq!(bytes[uv_base + 1], 41);
    let uv_row_539 = uv_base + 539 * coded_w;
    assert_eq!(bytes[uv_row_539], ((539 * 3 + 17) % 251) as u8);
    assert_eq!(bytes[uv_row_539 + 1], ((539 * 5 + 41) % 251) as u8);

    // 2. Source planes only sized to cropped 1920x1080 into 1920x1088 coded fd (scatter path).
    let y_crop_plane = YuvPlane {
        ptr: y_src.as_ptr(),
        len: coded_w * crop_h,
        row_stride: coded_w,
        pixel_stride: 1,
    };
    let u_crop_plane = YuvPlane {
        ptr: u_src.as_ptr(),
        len: uv_w * (crop_h / 2),
        row_stride: uv_w,
        pixel_stride: 1,
    };
    let v_crop_plane = YuvPlane {
        ptr: v_src.as_ptr(),
        len: uv_w * (crop_h / 2),
        row_stride: uv_w,
        pixel_stride: 1,
    };
    let fd_scatter = make_sealed_fd(coded_total as u64);
    // SAFETY: Source buffers are valid for cropped lengths and disjoint from `fd_scatter`.
    let scatter_layout = unsafe {
        write_nv12_coded_to_sealed_fd(
            y_crop_plane,
            u_crop_plane,
            v_crop_plane,
            coded_w,
            coded_h,
            crop,
            fd_scatter.as_fd(),
        )
    }
    .expect("write scattered NV12");
    assert_eq!(scatter_layout, layout);
    // SAFETY: Reading back from test fd after writer unmapped.
    let map_s =
        unsafe { RawMmap::map_sealed_memfd(fd_scatter.as_fd(), coded_total, ProtFlags::READ) }
            .expect("mmap scatter");
    let sbytes = map_s.as_slice();
    assert_eq!(sbytes[uv_base], 17);
    assert_eq!(sbytes[uv_base + 1], 41);
    assert_eq!(sbytes[uv_row_539], ((539 * 3 + 17) % 251) as u8);
    assert_eq!(sbytes[uv_row_539 + 1], ((539 * 5 + 41) % 251) as u8);

    // 3. Undersized pre-SourceChange capture fd (sized for 1920x1080) falls back cleanly.
    let cropped_total = coded_w * crop_h * 3 / 2;
    let fd_small = make_sealed_fd(cropped_total as u64);
    // SAFETY: Source buffers are valid and disjoint from `fd_small`.
    let small_layout = unsafe {
        write_nv12_coded_to_sealed_fd(
            y_plane,
            u_plane,
            v_plane,
            coded_w,
            coded_h,
            crop,
            fd_small.as_fd(),
        )
    }
    .expect("write fallback cropped NV12");
    assert_eq!(small_layout.width, 1920);
    assert_eq!(small_layout.height, 1080);
    assert_eq!(small_layout.uv_offset, (1920 * 1080) as u32);
    assert!(small_layout.cropped_to_origin);
}

#[test]
fn capture_mmap_cache_reuses_vma_across_dup_fds_and_replaces_on_new_inode() {
    let (w, h) = (32usize, 16usize);
    let total = w * h * 3 / 2;
    let crop = CropRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    let make_planes = |y_buf: &[u8], u_buf: &[u8], v_buf: &[u8]| {
        (
            YuvPlane {
                ptr: y_buf.as_ptr(),
                len: y_buf.len(),
                row_stride: w,
                pixel_stride: 1,
            },
            YuvPlane {
                ptr: u_buf.as_ptr(),
                len: u_buf.len(),
                row_stride: w / 2,
                pixel_stride: 1,
            },
            YuvPlane {
                ptr: v_buf.as_ptr(),
                len: v_buf.len(),
                row_stride: w / 2,
                pixel_stride: 1,
            },
        )
    };

    let cache = CaptureMmapCache::new();
    let fd1 = make_sealed_fd(total as u64);
    let fd1_dup = fd1.try_clone().expect("dup fd1");

    let (y1, u1, v1) = (
        vec![0x11u8; w * h],
        vec![0x22u8; w * h / 4],
        vec![0x33u8; w * h / 4],
    );
    let (yp1, up1, vp1) = make_planes(&y1, &u1, &v1);
    // SAFETY: Source buffers are valid and disjoint from `fd1`.
    unsafe { cache.write_nv12_coded(0, yp1, up1, vp1, w, h, crop, fd1.as_fd()) }
        .expect("first write");
    let ptr_after_first = cache.cached_ptr(0).expect("slot 0 cached");
    assert_eq!(cache.len(), 1);

    // Second frame via dup'd FD (simulating SCM_RIGHTS on next QBUF) hits exact same VMA.
    let (y2, u2, v2) = (
        vec![0x44u8; w * h],
        vec![0x55u8; w * h / 4],
        vec![0x66u8; w * h / 4],
    );
    let (yp2, up2, vp2) = make_planes(&y2, &u2, &v2);
    // SAFETY: Source buffers are valid and disjoint from `fd1_dup`.
    unsafe { cache.write_nv12_coded(0, yp2, up2, vp2, w, h, crop, fd1_dup.as_fd()) }
        .expect("cached write");
    assert_eq!(cache.cached_ptr(0), Some(ptr_after_first));

    // SAFETY: Reading back test fd after write.
    let verify1 =
        unsafe { RawMmap::map_sealed_memfd(fd1.as_fd(), total, ProtFlags::READ) }.expect("verify1");
    assert!(verify1.as_slice()[..w * h].iter().all(|&b| b == 0x44));
    assert_eq!(&verify1.as_slice()[w * h..w * h + 2], &[0x55, 0x66]);

    // New memfd inode on same slot (simulating SourceChange) replaces mapping cleanly.
    let fd2 = make_sealed_fd(total as u64);
    // SAFETY: Source buffers are valid and disjoint from `fd2`.
    unsafe { cache.write_nv12_coded(0, yp1, up1, vp1, w, h, crop, fd2.as_fd()) }
        .expect("replaced write");
    assert_eq!(cache.len(), 1);
    // SAFETY: Reading back test fd2 after write.
    let verify2 =
        unsafe { RawMmap::map_sealed_memfd(fd2.as_fd(), total, ProtFlags::READ) }.expect("verify2");
    assert!(verify2.as_slice()[..w * h].iter().all(|&b| b == 0x11));

    cache.remove(0);
    assert_eq!(cache.len(), 0);
    cache.clear();
    assert_eq!(cache.len(), 0);
}
