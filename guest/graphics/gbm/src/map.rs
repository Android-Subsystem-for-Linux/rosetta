//! GBM buffer object CPU mapping (`gbm_bo_map`, `gbm_bo_unmap`, `gbm_bo_write`).

use std::ffi::{c_int, c_void};
use std::ptr;

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use crate::{GBM_BO_TRANSFER_READ, drm};
use crate::{GBM_BO_TRANSFER_WRITE, gbm_bo};
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use asl_drm_uapi::RawMmap;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use rustix::mm::ProtFlags;
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use std::os::fd::BorrowedFd;

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
struct MappedRegion {
    _mapping: RawMmap,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    flags: u32,
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_map(
    bo: *mut gbm_bo,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    flags: u32,
    stride: *mut u32,
    map_data: *mut *mut c_void,
) -> *mut c_void {
    if bo.is_null() || stride.is_null() || map_data.is_null() || width == 0 || height == 0 {
        return ptr::null_mut();
    }
    // SAFETY: `bo` is non-null and alive for the duration of this call.
    let bo_ref = unsafe { &*bo };
    if x.checked_add(width).is_none_or(|end| end > bo_ref.width)
        || y.checked_add(height).is_none_or(|end| end > bo_ref.height)
    {
        return ptr::null_mut();
    }
    let Some(fmt) = drm::format_info(bo_ref.format) else {
        return ptr::null_mut();
    };
    let Some(byte_off) = fmt.map_byte_offset(bo_ref.stride, bo_ref.size, x, y, width, height)
    else {
        return ptr::null_mut();
    };
    if (flags & GBM_BO_TRANSFER_READ) != 0 {
        let mut xfer = drm::DrmVirtgpuTransfer {
            bo_handle: bo_ref.bo_handle,
            box_: drm::DrmVirtgpu3dBox {
                x,
                y,
                z: 0,
                w: width,
                h: height,
                d: 1,
            },
            level: 0,
            offset: 0,
            stride: bo_ref.stride,
            layer_stride: 0,
        };
        let mut wait = drm::DrmVirtgpuWait {
            handle: bo_ref.bo_handle,
            flags: 0,
        };
        // SAFETY: `bo_ref.fd` and `bo_ref.bo_handle` belong to this live BO.
        unsafe {
            let _ = drm::ioctl_retry(
                bo_ref.fd,
                drm::DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST,
                &mut xfer,
            );
            let _ = drm::ioctl_retry(bo_ref.fd, drm::DRM_IOCTL_VIRTGPU_WAIT, &mut wait);
        }
    }
    let mut map_req = drm::DrmVirtgpuMap {
        offset: 0,
        handle: bo_ref.bo_handle,
        pad: 0,
    };
    // SAFETY: `bo_ref.fd` is a valid DRM FD and `map_req` matches `drm_virtgpu_map`.
    if unsafe { drm::ioctl_retry(bo_ref.fd, drm::DRM_IOCTL_VIRTGPU_MAP, &mut map_req) } != 0 {
        return ptr::null_mut();
    }
    let len = bo_ref.size as usize;
    let prot = if (flags & GBM_BO_TRANSFER_WRITE) != 0 {
        ProtFlags::READ | ProtFlags::WRITE
    } else {
        ProtFlags::READ
    };
    // SAFETY: maps the GEM backing object at the fake mmap offset returned by `DRM_IOCTL_VIRTGPU_MAP`.
    let Ok(mapping) = (unsafe {
        RawMmap::map_shared(BorrowedFd::borrow_raw(bo_ref.fd), len, prot, map_req.offset)
    }) else {
        return ptr::null_mut();
    };
    let base = mapping.as_u8_ptr();
    let region = Box::into_raw(Box::new(MappedRegion {
        _mapping: mapping,
        x,
        y,
        width,
        height,
        flags,
    }));
    // SAFETY: `stride` and `map_data` were checked non-null above.
    unsafe {
        *stride = bo_ref.stride;
        *map_data = region.cast();
    }
    // SAFETY: `map_byte_offset` validated `byte_off < end_off <= len`.
    unsafe { base.add(byte_off).cast() }
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_map(
    _bo: *mut gbm_bo,
    _x: u32,
    _y: u32,
    _width: u32,
    _height: u32,
    _flags: u32,
    _stride: *mut u32,
    _map_data: *mut *mut c_void,
) -> *mut c_void {
    ptr::null_mut()
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_unmap(bo: *mut gbm_bo, map_data: *mut c_void) {
    if bo.is_null() || map_data.is_null() {
        return;
    }
    // SAFETY: `map_data` was produced by `gbm_bo_map`.
    let region = unsafe { Box::from_raw(map_data.cast::<MappedRegion>()) };
    // SAFETY: `bo` is alive during `gbm_bo_unmap`.
    let bo_ref = unsafe { &*bo };
    if (region.flags & GBM_BO_TRANSFER_WRITE) != 0 {
        let mut xfer = drm::DrmVirtgpuTransfer {
            bo_handle: bo_ref.bo_handle,
            box_: drm::DrmVirtgpu3dBox {
                x: region.x,
                y: region.y,
                z: 0,
                w: region.width,
                h: region.height,
                d: 1,
            },
            level: 0,
            offset: 0,
            stride: bo_ref.stride,
            layer_stride: 0,
        };
        let mut wait = drm::DrmVirtgpuWait {
            handle: bo_ref.bo_handle,
            flags: 0,
        };
        // SAFETY: flushes CPU writes to host ColorBuffer before unmapping.
        unsafe {
            let _ = drm::ioctl_retry(
                bo_ref.fd,
                drm::DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST,
                &mut xfer,
            );
            let _ = drm::ioctl_retry(bo_ref.fd, drm::DRM_IOCTL_VIRTGPU_WAIT, &mut wait);
        }
    }
    // `region` drops here after `TRANSFER_TO_HOST` completes, unmapping `_mapping`.
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_unmap(_bo: *mut gbm_bo, _map_data: *mut c_void) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_write(bo: *mut gbm_bo, buf: *const c_void, count: usize) -> c_int {
    if bo.is_null() || buf.is_null() {
        return -1;
    }
    // SAFETY: `bo` is validated non-null.
    let (w, h, size) = unsafe { ((*bo).width, (*bo).height, (*bo).size as usize) };
    if count > size {
        return -1;
    }
    let mut stride = 0u32;
    let mut map_data = ptr::null_mut();
    // SAFETY: maps the full BO for write transfer.
    let dst = unsafe {
        gbm_bo_map(
            bo,
            0,
            0,
            w,
            h,
            GBM_BO_TRANSFER_WRITE,
            &mut stride,
            &mut map_data,
        )
    };
    if dst.is_null() {
        return -1;
    }
    // SAFETY: `count <= size` and both pointers are valid for `count` bytes.
    unsafe {
        ptr::copy_nonoverlapping(buf.cast::<u8>(), dst.cast::<u8>(), count);
        gbm_bo_unmap(bo, map_data);
    }
    0
}
