//! GBM buffer object allocation, PRIME import/export, accessors, and lifecycle.

use std::ffi::{c_int, c_uint, c_void};
use std::ptr;

use crate::{
    DestroyUserDataFn, GBM_BO_IMPORT_FD, GBM_BO_IMPORT_FD_MODIFIER, GBM_BO_USE_PROTECTED, drm,
    gbm_bo, gbm_bo_handle, gbm_device, gbm_import_fd_data, gbm_import_fd_modifier_data,
};

#[cfg(target_os = "linux")]
unsafe fn create_bo_inner(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
) -> *mut gbm_bo {
    if gbm.is_null() || width == 0 || height == 0 || (flags & GBM_BO_USE_PROTECTED) != 0 {
        return ptr::null_mut();
    }
    let canon = drm::canonicalize_format(format);
    let Some(virgl_format) = drm::format_to_virgl(canon) else {
        return ptr::null_mut();
    };
    let Some(stride) = width.checked_mul(4) else {
        return ptr::null_mut();
    };
    let Some(size) = stride.checked_mul(height) else {
        return ptr::null_mut();
    };
    // SAFETY: `gbm` is validated non-null above.
    let fd = unsafe { (*gbm).fd };
    let mut create = drm::DrmVirtgpuResourceCreate {
        target: drm::PIPE_TEXTURE_2D,
        format: virgl_format,
        bind: drm::VIRGL_BIND_RENDER_TARGET | drm::VIRGL_BIND_LINEAR | drm::VIRGL_BIND_SHARED,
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
    Box::into_raw(Box::new(gbm_bo {
        device: gbm,
        fd,
        bo_handle: create.bo_handle,
        width,
        height,
        stride,
        size,
        format: canon,
        user_data: ptr::null_mut(),
        destroy_user_data: None,
    }))
}

#[cfg(not(target_os = "linux"))]
unsafe fn create_bo_inner(
    _gbm: *mut gbm_device,
    _width: u32,
    _height: u32,
    _format: u32,
    _flags: u32,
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
    // SAFETY: forwards validated GBM arguments.
    unsafe { create_bo_inner(gbm, width, height, format, flags) }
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
    if count > 0 {
        if modifiers.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: caller provides `count` valid modifier entries.
        let mods = unsafe { std::slice::from_raw_parts(modifiers, count as usize) };
        if !mods.iter().copied().any(drm::modifier_supported) {
            return ptr::null_mut();
        }
    }
    // SAFETY: forwards validated GBM arguments.
    unsafe { create_bo_inner(gbm, width, height, format, flags) }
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

#[cfg(target_os = "linux")]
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
    let (prime_fd, width, height, stride, format) = match type_ {
        GBM_BO_IMPORT_FD => {
            // SAFETY: caller specifies `GBM_BO_IMPORT_FD` with `gbm_import_fd_data*`.
            let data = unsafe { &*(buffer as *const gbm_import_fd_data) };
            (data.fd, data.width, data.height, data.stride, data.format)
        }
        GBM_BO_IMPORT_FD_MODIFIER => {
            // SAFETY: caller specifies `GBM_BO_IMPORT_FD_MODIFIER` with `gbm_import_fd_modifier_data*`.
            let data = unsafe { &*(buffer as *const gbm_import_fd_modifier_data) };
            if data.num_fds != 1
                || data.offsets[0] != 0
                || data.strides[0] <= 0
                || !drm::modifier_supported(data.modifier)
            {
                return ptr::null_mut();
            }
            (
                data.fds[0],
                data.width,
                data.height,
                data.strides[0] as u32,
                data.format,
            )
        }
        _ => return ptr::null_mut(),
    };
    let canon = drm::canonicalize_format(format);
    if prime_fd < 0
        || width == 0
        || height == 0
        || stride < width.saturating_mul(4)
        || drm::format_to_virgl(canon).is_none()
    {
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
        stride.saturating_mul(height)
    };
    Box::into_raw(Box::new(gbm_bo {
        device: gbm,
        fd: dev_fd,
        bo_handle: prime.handle,
        width,
        height,
        stride,
        size,
        format: canon,
        user_data: ptr::null_mut(),
        destroy_user_data: None,
    }))
}

#[cfg(not(target_os = "linux"))]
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
    if bo.is_null() || plane != 0 {
        0
    } else {
        // SAFETY: `bo` is non-null.
        unsafe { (*bo).stride }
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
    if bo.is_null() { 0 } else { 32 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_offset(_bo: *mut gbm_bo, _plane: c_int) -> u32 {
    0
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
    if bo.is_null() || plane != 0 {
        gbm_bo_handle { s32: -1 }
    } else {
        // SAFETY: forwards validated plane 0 query.
        unsafe { gbm_bo_get_handle(bo) }
    }
}

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_fd(_bo: *mut gbm_bo) -> c_int {
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_fd_for_plane(bo: *mut gbm_bo, plane: c_int) -> c_int {
    if plane != 0 {
        return -1;
    }
    // SAFETY: single-plane linear BOs share plane 0's PRIME FD.
    unsafe { gbm_bo_get_fd(bo) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_modifier(bo: *mut gbm_bo) -> u64 {
    if bo.is_null() {
        drm::DRM_FORMAT_MOD_INVALID
    } else {
        drm::DRM_FORMAT_MOD_LINEAR
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_bo_get_plane_count(bo: *mut gbm_bo) -> c_int {
    if bo.is_null() { 0 } else { 1 }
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
    #[cfg(target_os = "linux")]
    {
        let mut close = drm::DrmGemClose {
            handle: bo_box.bo_handle,
            pad: 0,
        };
        // SAFETY: closes the GEM handle owned by this BO.
        let _ = unsafe { drm::ioctl_retry(bo_box.fd, drm::DRM_IOCTL_GEM_CLOSE, &mut close) };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = bo_box;
}
