//! GBM buffer object allocation, PRIME import/export, accessors, and lifecycle.

use std::ffi::{c_int, c_uint, c_void};
use std::ptr;

use crate::{DestroyUserDataFn, drm, gbm_bo, gbm_bo_handle, gbm_device};
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use crate::{
    GBM_BO_IMPORT_FD, GBM_BO_IMPORT_FD_MODIFIER, GBM_BO_USE_PROTECTED, gbm_import_fd_data,
    gbm_import_fd_modifier_data,
};
#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
use std::os::fd::BorrowedFd;

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
fn set_errno(err: c_int) {
    // SAFETY: `__errno_location` returns the thread-local errno pointer on Linux.
    unsafe {
        *libc::__errno_location() = err;
    }
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
pub(crate) unsafe fn create_bo_inner(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    linear: bool,
) -> *mut gbm_bo {
    if gbm.is_null() || width == 0 || height == 0 || (flags & GBM_BO_USE_PROTECTED) != 0 {
        return ptr::null_mut();
    }
    let Some(fmt) = drm::format_info(format) else {
        return ptr::null_mut();
    };
    let Some((stride, size)) = fmt.stride_and_size(width, height) else {
        return ptr::null_mut();
    };
    // SAFETY: `gbm` is validated non-null above.
    let fd = unsafe { (*gbm).fd };
    let mut bind = drm::VIRGL_BIND_RENDER_TARGET | drm::VIRGL_BIND_SHARED;
    if linear {
        bind |= drm::VIRGL_BIND_LINEAR;
    }
    let mut create = drm::DrmVirtgpuResourceCreate {
        target: drm::PIPE_TEXTURE_2D,
        format: fmt.virgl,
        bind,
        width,
        height,
        depth: 1,
        array_size: 1,
        last_level: 0,
        nr_samples: 0,
        flags: 0,
        bo_handle: 0,
        res_handle: 0,
        size,
        stride,
    };
    // SAFETY: `fd` is a valid DRM virtio-gpu FD and `create` matches UAPI layout.
    if unsafe { drm::ioctl_retry(fd, drm::DRM_IOCTL_VIRTGPU_RESOURCE_CREATE, &mut create) } != 0 {
        return ptr::null_mut();
    }
    let mut wait = drm::DrmVirtgpuWait {
        handle: create.bo_handle,
        flags: 0,
    };
    // SAFETY: `create.bo_handle` was just returned by `RESOURCE_CREATE`.
    let _ = unsafe { drm::ioctl_retry(fd, drm::DRM_IOCTL_VIRTGPU_WAIT, &mut wait) };
    let modifier = if linear {
        drm::DRM_FORMAT_MOD_LINEAR
    } else {
        drm::DRM_FORMAT_MOD_INVALID
    };
    let planes = fmt.planes;
    let mut strides = [0u32; 4];
    let mut offsets = [0u32; 4];
    strides[0] = stride;
    if planes == 2 {
        strides[1] = stride;
        offsets[1] = stride.saturating_mul(height);
    }
    Box::into_raw(Box::new(gbm_bo {
        device: gbm,
        fd,
        bo_handle: create.bo_handle,
        width,
        height,
        stride,
        size,
        format: fmt.fourcc,
        modifier,
        planes,
        strides,
        offsets,
        user_data: ptr::null_mut(),
        destroy_user_data: None,
    }))
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
pub(crate) unsafe fn create_bo_inner(
    _gbm: *mut gbm_device,
    _width: u32,
    _height: u32,
    _format: u32,
    _flags: u32,
    _linear: bool,
) -> *mut gbm_bo {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_create(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
) -> *mut gbm_bo {
    let linear = drm::select_linear_layout(flags, None);
    // SAFETY: forwards validated GBM arguments.
    unsafe { create_bo_inner(gbm, width, height, format, flags, linear) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_create_with_modifiers2(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    modifiers: *const u64,
    count: c_uint,
    flags: u32,
) -> *mut gbm_bo {
    let linear = if count > 0 {
        if modifiers.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: caller provides `count` valid modifier entries.
        let mods = unsafe { std::slice::from_raw_parts(modifiers, count as usize) };
        if !mods.iter().copied().any(drm::modifier_supported) {
            return ptr::null_mut();
        }
        drm::select_linear_layout(flags, Some(mods))
    } else {
        drm::select_linear_layout(flags, None)
    };
    // SAFETY: forwards validated GBM arguments.
    unsafe { create_bo_inner(gbm, width, height, format, flags, linear) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_create_with_modifiers(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    modifiers: *const u64,
    count: c_uint,
) -> *mut gbm_bo {
    // SAFETY: forwards to `gbm_bo_create_with_modifiers2` with default flags.
    unsafe { gbm_bo_create_with_modifiers2(gbm, width, height, format, modifiers, count, 0) }
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_import(
    gbm: *mut gbm_device,
    type_: u32,
    buffer: *mut c_void,
    flags: u32,
) -> *mut gbm_bo {
    if gbm.is_null() || buffer.is_null() || (flags & GBM_BO_USE_PROTECTED) != 0 {
        return ptr::null_mut();
    }
    let (prime_fd, width, height, stride, format, modifier, planes, strides, offsets) = match type_
    {
        GBM_BO_IMPORT_FD => {
            // SAFETY: caller specifies `GBM_BO_IMPORT_FD` with `gbm_import_fd_data*`.
            let data = unsafe { &*(buffer as *const gbm_import_fd_data) };
            let mut strides = [0u32; 4];
            strides[0] = data.stride;
            (
                data.fd,
                data.width,
                data.height,
                data.stride,
                data.format,
                drm::DRM_FORMAT_MOD_INVALID,
                1u32,
                strides,
                [0u32; 4],
            )
        }
        GBM_BO_IMPORT_FD_MODIFIER => {
            // SAFETY: caller specifies `GBM_BO_IMPORT_FD_MODIFIER` with `gbm_import_fd_modifier_data*`.
            let data = unsafe { &*(buffer as *const gbm_import_fd_modifier_data) };
            let Some(fmt) = drm::format_info(data.format) else {
                return ptr::null_mut();
            };
            if !drm::modifier_supported(data.modifier) {
                set_errno(libc::ENOTSUP);
                return ptr::null_mut();
            }
            if data.num_fds == 0
                || data.num_fds > fmt.planes.min(4)
                || data.strides[0] <= 0
                || data.offsets[0] < 0
            {
                return ptr::null_mut();
            }
            let mut strides = [0u32; 4];
            let mut offsets = [0u32; 4];
            for i in 0..data.num_fds as usize {
                if data.fds[i] < 0 || data.strides[i] <= 0 || data.offsets[i] < 0 {
                    return ptr::null_mut();
                }
                strides[i] = data.strides[i] as u32;
                offsets[i] = data.offsets[i] as u32;
            }
            if data.num_fds > 1 {
                // SAFETY: `data.fds[0]` was validated non-negative above.
                let Some(base_id) =
                    asl_drm_uapi::fd_inode_id(unsafe { BorrowedFd::borrow_raw(data.fds[0]) })
                else {
                    return ptr::null_mut();
                };
                for &plane_fd in &data.fds[1..data.num_fds as usize] {
                    // SAFETY: `plane_fd` was validated non-negative above.
                    let Some(plane_id) =
                        asl_drm_uapi::fd_inode_id(unsafe { BorrowedFd::borrow_raw(plane_fd) })
                    else {
                        return ptr::null_mut();
                    };
                    if plane_id != base_id {
                        set_errno(libc::ENOTSUP);
                        return ptr::null_mut();
                    }
                }
            }
            (
                data.fds[0],
                data.width,
                data.height,
                data.strides[0] as u32,
                data.format,
                data.modifier,
                data.num_fds,
                strides,
                offsets,
            )
        }
        _ => return ptr::null_mut(),
    };
    let Some(fmt) = drm::format_info(format) else {
        return ptr::null_mut();
    };
    let Some((min_stride, _)) = fmt.stride_and_size(width, height) else {
        return ptr::null_mut();
    };
    if prime_fd < 0 || width == 0 || height == 0 || stride < min_stride {
        return ptr::null_mut();
    }
    // SAFETY: `gbm` is validated non-null above.
    let dev_fd = unsafe { (*gbm).fd };
    let mut prime = drm::DrmPrimeHandle {
        handle: 0,
        flags: 0,
        fd: prime_fd,
    };
    // SAFETY: `dev_fd` is a live DRM FD and `prime` matches `drm_prime_handle`.
    if unsafe { drm::ioctl_retry(dev_fd, drm::DRM_IOCTL_PRIME_FD_TO_HANDLE, &mut prime) } != 0 {
        return ptr::null_mut();
    }
    let mut info = drm::DrmVirtgpuResourceInfo {
        bo_handle: prime.handle,
        ..Default::default()
    };
    // SAFETY: `prime.handle` was just returned by `PRIME_FD_TO_HANDLE`.
    let size = if unsafe {
        drm::ioctl_retry(dev_fd, drm::DRM_IOCTL_VIRTGPU_RESOURCE_INFO, &mut info)
    } == 0
        && info.size > 0
    {
        info.size
    } else {
        fmt.total_size_for_stride(stride, height)
            .unwrap_or_else(|| stride.saturating_mul(height))
    };
    Box::into_raw(Box::new(gbm_bo {
        device: gbm,
        fd: dev_fd,
        bo_handle: prime.handle,
        width,
        height,
        stride,
        size,
        format: fmt.fourcc,
        modifier,
        planes,
        strides,
        offsets,
        user_data: ptr::null_mut(),
        destroy_user_data: None,
    }))
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_import(
    _gbm: *mut gbm_device,
    _type: u32,
    _buffer: *mut c_void,
    _flags: u32,
) -> *mut gbm_bo {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_width(bo: *mut gbm_bo) -> u32 {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).width }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_height(bo: *mut gbm_bo) -> u32 {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).height }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_stride(bo: *mut gbm_bo) -> u32 {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).stride }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_stride_for_plane(bo: *mut gbm_bo, plane: c_int) -> u32 {
    if bo.is_null() || plane < 0 {
        return 0;
    }
    // SAFETY: `bo` is non-null.
    let bo_ref = unsafe { &*bo };
    let idx = plane as usize;
    if idx < bo_ref.planes as usize && idx < bo_ref.strides.len() {
        bo_ref.strides[idx]
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_format(bo: *mut gbm_bo) -> u32 {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).format }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_bpp(bo: *mut gbm_bo) -> u32 {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        drm::format_info(unsafe { (*bo).format }).map_or(0, |f| f.bpp)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_offset(bo: *mut gbm_bo, plane: c_int) -> u32 {
    if bo.is_null() || plane < 0 {
        return 0;
    }
    // SAFETY: `bo` is non-null.
    let bo_ref = unsafe { &*bo };
    let idx = plane as usize;
    if idx < bo_ref.planes as usize && idx < bo_ref.offsets.len() {
        bo_ref.offsets[idx]
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_device(bo: *mut gbm_bo) -> *mut gbm_device {
    if bo.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).device }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_handle(bo: *mut gbm_bo) -> gbm_bo_handle {
    if bo.is_null() {
        gbm_bo_handle { s32: -1 }
    } else {
        // SAFETY: `bo` is non-null.
        gbm_bo_handle {
            u32_: unsafe { (*bo).bo_handle },
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_handle_for_plane(
    bo: *mut gbm_bo,
    plane: c_int,
) -> gbm_bo_handle {
    if bo.is_null() || plane < 0 {
        return gbm_bo_handle { s32: -1 };
    }
    // SAFETY: `bo` is non-null.
    if (plane as u32) >= unsafe { (*bo).planes } {
        return gbm_bo_handle { s32: -1 };
    }
    // SAFETY: all planes share the single backing virtio-gpu AHB GEM handle.
    unsafe { gbm_bo_get_handle(bo) }
}

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_fd(bo: *mut gbm_bo) -> c_int {
    if bo.is_null() {
        return -1;
    }
    // SAFETY: `bo` is non-null.
    let bo_ref = unsafe { &*bo };
    let mut prime = drm::DrmPrimeHandle {
        handle: bo_ref.bo_handle,
        flags: drm::DRM_CLOEXEC | drm::DRM_RDWR,
        fd: -1,
    };
    // SAFETY: exports a new PRIME dma-buf FD owned by the caller.
    if unsafe { drm::ioctl_retry(bo_ref.fd, drm::DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime) } != 0 {
        return -1;
    }
    prime.fd
}

#[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_fd(_bo: *mut gbm_bo) -> c_int {
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_fd_for_plane(bo: *mut gbm_bo, plane: c_int) -> c_int {
    if bo.is_null() || plane < 0 {
        return -1;
    }
    // SAFETY: `bo` is non-null.
    if (plane as u32) >= unsafe { (*bo).planes } {
        return -1;
    }
    // SAFETY: multi-plane YUV/tiled BOs share the single backing AHB PRIME FD.
    unsafe { gbm_bo_get_fd(bo) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_modifier(bo: *mut gbm_bo) -> u64 {
    if bo.is_null() {
        drm::DRM_FORMAT_MOD_INVALID
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).modifier }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_plane_count(bo: *mut gbm_bo) -> c_int {
    if bo.is_null() {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).planes as c_int }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_set_user_data(
    bo: *mut gbm_bo,
    data: *mut c_void,
    destroy_user_data: Option<DestroyUserDataFn>,
) {
    if bo.is_null() {
        return;
    }
    // SAFETY: `bo` is non-null and exclusively modified by its caller.
    unsafe {
        (*bo).user_data = data;
        (*bo).destroy_user_data = destroy_user_data;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_user_data(bo: *mut gbm_bo) -> *mut c_void {
    if bo.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).user_data }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_destroy(bo: *mut gbm_bo) {
    if bo.is_null() {
        return;
    }
    // SAFETY: invoke optional user-data destructor before releasing the BO itself.
    unsafe {
        if let Some(cb) = (*bo).destroy_user_data {
            cb(bo, (*bo).user_data);
        }
    }
    // SAFETY: `bo` was allocated by `gbm_bo_create*` or `gbm_bo_import`.
    let bo_box = unsafe { Box::from_raw(bo) };
    #[cfg(all(target_os = "linux", feature = "linux-uapi"))]
    {
        let mut close = drm::DrmGemClose {
            handle: bo_box.bo_handle,
            pad: 0,
        };
        // SAFETY: closes the GEM handle owned by this BO.
        let _ = unsafe { drm::ioctl_retry(bo_box.fd, drm::DRM_IOCTL_GEM_CLOSE, &mut close) };
    }
    #[cfg(not(all(target_os = "linux", feature = "linux-uapi")))]
    let _ = bo_box;
}
