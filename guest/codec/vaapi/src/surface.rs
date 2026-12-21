//! VA-API surface creation, DRM PRIME / DRM PRIME 2 external dma-buf import, and teardown.

use crate::{
    caps::DriverCaps,
    driver::{ExternalSurface, SurfState, Surface, get_driver},
    sys,
};
use rustix::{
    fd::{BorrowedFd, OwnedFd},
    fs::fstat,
    io::fcntl_dupfd_cloexec,
};
use std::{
    ffi::{c_int, c_uint, c_void},
    ptr,
    sync::Arc,
};

pub(crate) fn va_or_drm_fourcc_to_v4l2(va_fcc: u32, drm_fcc: u32) -> Option<(u32, u32)> {
    let map_one = |fcc: u32| -> Option<(u32, u32)> {
        match fcc {
            f if f == sys::VA_FOURCC_NV12 || f == sys::ASL_DRM_FORMAT_NV12 => {
                Some((sys::VA_FOURCC_NV12, sys::ASL_V4L2_PIX_FMT_NV12))
            }
            f if f == sys::VA_FOURCC_P010 || f == sys::ASL_DRM_FORMAT_P010 => {
                Some((sys::VA_FOURCC_P010, sys::ASL_V4L2_PIX_FMT_P010))
            }
            f if f == sys::VA_FOURCC_BGRA || f == sys::ASL_DRM_FORMAT_ARGB8888 => {
                Some((sys::VA_FOURCC_BGRA, sys::ASL_V4L2_PIX_FMT_ABGR32))
            }
            f if f == sys::VA_FOURCC_BGRX || f == sys::ASL_DRM_FORMAT_XRGB8888 => {
                Some((sys::VA_FOURCC_BGRX, sys::ASL_V4L2_PIX_FMT_XBGR32))
            }
            f if f == sys::VA_FOURCC_RGBA || f == sys::ASL_DRM_FORMAT_ABGR8888 => {
                Some((sys::VA_FOURCC_RGBA, sys::ASL_V4L2_PIX_FMT_RGBA32))
            }
            f if f == sys::VA_FOURCC_RGBX || f == sys::ASL_DRM_FORMAT_XBGR8888 => {
                Some((sys::VA_FOURCC_RGBX, sys::ASL_V4L2_PIX_FMT_RGBX32))
            }
            f if f == sys::VA_FOURCC_ARGB || f == sys::ASL_DRM_FORMAT_BGRA8888 => {
                Some((sys::VA_FOURCC_ARGB, sys::ASL_V4L2_PIX_FMT_ARGB32))
            }
            f if f == sys::VA_FOURCC_XRGB || f == sys::ASL_DRM_FORMAT_BGRX8888 => {
                Some((sys::VA_FOURCC_XRGB, sys::ASL_V4L2_PIX_FMT_XRGB32))
            }
            _ => None,
        }
    };
    map_one(va_fcc).or_else(|| map_one(drm_fcc))
}

fn dup_external_fd(raw_fd: c_int) -> Result<OwnedFd, sys::VAStatus> {
    if raw_fd < 0 {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    // SAFETY: Caller passes an open DRM PRIME / dma-buf FD; `F_DUPFD_CLOEXEC` duplicates it
    // without taking ownership of or closing the caller's descriptor per libva contract.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    fcntl_dupfd_cloexec(borrowed, 0)
        .map_err(|_| sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus)
}

fn default_stride_y(v4l2_fourcc: u32, width: u32) -> u32 {
    if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 {
        width
    } else if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
        width.saturating_mul(2)
    } else {
        width.saturating_mul(4)
    }
}

fn default_stride_uv(v4l2_fourcc: u32, width: u32, stride_y: u32) -> u32 {
    if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 {
        stride_y.max(width.div_ceil(2).saturating_mul(2))
    } else if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
        stride_y.max(width.div_ceil(2).saturating_mul(4))
    } else {
        0
    }
}

fn validate_external_fourcc(v4l2_fourcc: u32, caps: &DriverCaps) -> bool {
    match v4l2_fourcc {
        f if f == sys::ASL_V4L2_PIX_FMT_NV12 => true,
        f if f == sys::ASL_V4L2_PIX_FMT_P010 => caps.dec.has_p010,
        f if f == sys::ASL_V4L2_PIX_FMT_ABGR32 => caps.enc.inputs.abgr32 || !caps.enc.any(),
        f if f == sys::ASL_V4L2_PIX_FMT_XBGR32 => caps.enc.inputs.xbgr32 || !caps.enc.any(),
        f if f == sys::ASL_V4L2_PIX_FMT_ARGB32 => caps.enc.inputs.argb32 || !caps.enc.any(),
        f if f == sys::ASL_V4L2_PIX_FMT_XRGB32 => caps.enc.inputs.xrgb32 || !caps.enc.any(),
        f if f == sys::ASL_V4L2_PIX_FMT_RGBA32 => caps.enc.inputs.rgba32,
        f if f == sys::ASL_V4L2_PIX_FMT_RGBX32 => caps.enc.inputs.rgbx32,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_external_size(
    fd: &OwnedFd,
    declared_size: u32,
    v4l2_fourcc: u32,
    offset_y: u32,
    stride_y: u32,
    height: u32,
    uv_offset: u32,
    stride_uv: u32,
) -> u32 {
    if declared_size > 0 {
        return declared_size;
    }
    if let Ok(st) = fstat(fd)
        && st.st_size > 0
        && let Ok(sz) = u32::try_from(st.st_size)
    {
        return sz;
    }
    if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 || v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
        let uv_base = if uv_offset > 0 {
            uv_offset
        } else {
            offset_y.saturating_add(stride_y.saturating_mul(height))
        };
        let uv_pitch = if stride_uv > 0 { stride_uv } else { stride_y };
        uv_base.saturating_add(uv_pitch.saturating_mul(height.div_ceil(2)))
    } else {
        offset_y.saturating_add(stride_y.saturating_mul(height))
    }
}

fn import_drm_prime2(
    desc: &sys::VADRMPRIMESurfaceDescriptor,
    req_w: u32,
    req_h: u32,
    fallback_fourcc: u32,
    caps: &DriverCaps,
) -> Result<ExternalSurface, sys::VAStatus> {
    if desc.num_objects == 0 || desc.num_objects > 4 || desc.num_layers == 0 || desc.num_layers > 4
    {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    let obj_idx = desc.layers[0].object_index[0] as usize;
    if obj_idx >= desc.num_objects as usize {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    let obj = &desc.objects[obj_idx];
    let (va_fourcc, v4l2_fourcc) = va_or_drm_fourcc_to_v4l2(desc.fourcc, desc.layers[0].drm_format)
        .or_else(|| va_or_drm_fourcc_to_v4l2(fallback_fourcc, 0))
        .ok_or(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus)?;
    if !validate_external_fourcc(v4l2_fourcc, caps) {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    }

    let w = if desc.width > 0 { desc.width } else { req_w };
    let h = if desc.height > 0 { desc.height } else { req_h };
    if w == 0 || h == 0 {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    let offset_y = desc.layers[0].offset[0];
    let min_stride_y = default_stride_y(v4l2_fourcc, w);
    let stride_y = if desc.layers[0].pitch[0] > 0 {
        if desc.layers[0].pitch[0] < min_stride_y {
            return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
        }
        desc.layers[0].pitch[0]
    } else {
        min_stride_y
    };
    let (uv_offset, stride_uv) = if desc.num_layers >= 2 {
        if desc.layers[1].object_index[0] as usize != obj_idx {
            return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
        }
        (desc.layers[1].offset[0], desc.layers[1].pitch[0])
    } else if desc.layers[0].num_planes >= 2 {
        if desc.layers[0].object_index[1] as usize != obj_idx {
            return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
        }
        (desc.layers[0].offset[1], desc.layers[0].pitch[1])
    } else if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 || v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_P010
    {
        (
            offset_y.saturating_add(stride_y.saturating_mul(h)),
            default_stride_uv(v4l2_fourcc, w, stride_y),
        )
    } else {
        (0, 0)
    };
    let fd = dup_external_fd(obj.fd)?;
    let size = resolve_external_size(
        &fd,
        obj.size,
        v4l2_fourcc,
        offset_y,
        stride_y,
        h,
        uv_offset,
        stride_uv,
    );
    if offset_y >= size {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    Ok(ExternalSurface {
        fd,
        width: w,
        height: h,
        va_fourcc,
        v4l2_fourcc,
        stride_y,
        stride_uv,
        offset_y,
        uv_offset,
        size,
        drm_modifier: obj.drm_format_modifier,
    })
}

fn import_drm_prime_legacy(
    ext: &sys::VASurfaceAttribExternalBuffers,
    raw_fd: c_int,
    req_w: u32,
    req_h: u32,
    fallback_fourcc: u32,
    caps: &DriverCaps,
) -> Result<ExternalSurface, sys::VAStatus> {
    let (va_fourcc, v4l2_fourcc) = va_or_drm_fourcc_to_v4l2(ext.pixel_format, fallback_fourcc)
        .ok_or(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus)?;
    if !validate_external_fourcc(v4l2_fourcc, caps) {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    }
    let w = if ext.width > 0 { ext.width } else { req_w };
    let h = if ext.height > 0 { ext.height } else { req_h };
    if w == 0 || h == 0 {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    let offset_y = ext.offsets[0];
    let min_stride_y = default_stride_y(v4l2_fourcc, w);
    let stride_y = if ext.pitches[0] > 0 {
        if ext.pitches[0] < min_stride_y {
            return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
        }
        ext.pitches[0]
    } else {
        min_stride_y
    };
    let (uv_offset, stride_uv) = if ext.num_planes >= 2 {
        (ext.offsets[1], ext.pitches[1])
    } else if v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 || v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_P010
    {
        (
            offset_y.saturating_add(stride_y.saturating_mul(h)),
            default_stride_uv(v4l2_fourcc, w, stride_y),
        )
    } else {
        (0, 0)
    };
    let fd = dup_external_fd(raw_fd)?;
    let size = resolve_external_size(
        &fd,
        ext.data_size,
        v4l2_fourcc,
        offset_y,
        stride_y,
        h,
        uv_offset,
        stride_uv,
    );
    if offset_y >= size {
        return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
    }
    Ok(ExternalSurface {
        fd,
        width: w,
        height: h,
        va_fourcc,
        v4l2_fourcc,
        stride_y,
        stride_uv,
        offset_y,
        uv_offset,
        size,
        drm_modifier: 0,
    })
}

struct ParsedSurfaceAttribs {
    mem_type: u32,
    pixel_format: u32,
    ext_ptr: *const c_void,
}

fn parse_surface_attribs(
    attribs: *mut sys::VASurfaceAttrib,
    num_attribs: c_uint,
) -> Result<ParsedSurfaceAttribs, sys::VAStatus> {
    let mut parsed = ParsedSurfaceAttribs {
        mem_type: sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA,
        pixel_format: 0,
        ext_ptr: ptr::null(),
    };
    if attribs.is_null() || num_attribs == 0 {
        return Ok(parsed);
    }
    // SAFETY: Caller passes `attribs` pointing to `num_attribs` initialized `VASurfaceAttrib`s.
    let slice = unsafe { std::slice::from_raw_parts(attribs, num_attribs as usize) };
    for a in slice {
        match a.type_ {
            sys::VASurfaceAttribMemoryType if a.value.type_ == sys::VAGenericValueTypeInteger => {
                // SAFETY: `a.value.type_ == VAGenericValueTypeInteger` selects `value.i`.
                parsed.mem_type = unsafe { a.value.value.i } as u32;
            }
            sys::VASurfaceAttribPixelFormat if a.value.type_ == sys::VAGenericValueTypeInteger => {
                // SAFETY: `a.value.type_ == VAGenericValueTypeInteger` selects `value.i`.
                parsed.pixel_format = unsafe { a.value.value.i } as u32;
            }
            sys::VASurfaceAttribExternalBufferDescriptor
                if a.value.type_ == sys::VAGenericValueTypePointer =>
            {
                // SAFETY: `a.value.type_ == VAGenericValueTypePointer` selects `value.p`.
                parsed.ext_ptr = unsafe { a.value.value.p };
            }
            _ => {}
        }
    }
    if parsed.mem_type != 0
        && parsed.mem_type != sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA
        && parsed.mem_type != sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME
        && parsed.mem_type != sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2
    {
        return Err(sys::VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE as sys::VAStatus);
    }
    Ok(parsed)
}

fn build_surface_states(
    parsed: &ParsedSurfaceAttribs,
    n: usize,
    width: u32,
    height: u32,
    caps: &DriverCaps,
) -> Result<Vec<SurfState>, sys::VAStatus> {
    match parsed.mem_type {
        0 | sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA => Ok(vec![SurfState::Idle { owner_ctx: None }; n]),
        sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 => {
            if parsed.ext_ptr.is_null() {
                return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
            }
            // SAFETY: Per libva `DRM_PRIME_2` contract, `ext_ptr` points to `n` descriptors.
            let descs = unsafe {
                std::slice::from_raw_parts(
                    parsed.ext_ptr.cast::<sys::VADRMPRIMESurfaceDescriptor>(),
                    n,
                )
            };
            let mut imported = Vec::with_capacity(n);
            for desc in descs {
                imported.push(SurfState::External(Arc::new(import_drm_prime2(
                    desc,
                    width,
                    height,
                    parsed.pixel_format,
                    caps,
                )?)));
            }
            Ok(imported)
        }
        sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME => {
            if parsed.ext_ptr.is_null() {
                return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
            }
            // SAFETY: Per libva `DRM_PRIME` contract, `ext_ptr` points to `VASurfaceAttribExternalBuffers`.
            let ext = unsafe { &*parsed.ext_ptr.cast::<sys::VASurfaceAttribExternalBuffers>() };
            if ext.buffers.is_null() || (ext.num_buffers as usize) < n {
                return Err(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus);
            }
            // SAFETY: `ext.buffers` is non-null with at least `n` entries.
            let fds = unsafe { std::slice::from_raw_parts(ext.buffers, n) };
            let mut imported = Vec::with_capacity(n);
            for &raw in fds {
                imported.push(SurfState::External(Arc::new(import_drm_prime_legacy(
                    ext,
                    raw as c_int,
                    width,
                    height,
                    parsed.pixel_format,
                    caps,
                )?)));
            }
            Ok(imported)
        }
        _ => Err(sys::VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE as sys::VAStatus),
    }
}

pub(crate) unsafe extern "C" fn va_create_surfaces2(
    ctx: sys::VADriverContextP,
    format: c_uint,
    width: c_uint,
    height: c_uint,
    surfaces: *mut sys::VASurfaceID,
    num_surfaces: c_uint,
    attribs: *mut sys::VASurfaceAttrib,
    num_attribs: c_uint,
) -> sys::VAStatus {
    if num_surfaces == 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    if surfaces.is_null() || width == 0 || height == 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    let parsed = match parse_surface_attribs(attribs, num_attribs) {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let n = num_surfaces as usize;
    let states = match build_surface_states(&parsed, n, width, height, &d.caps) {
        Ok(s) => s,
        Err(st) => return st,
    };

    let mut st = d.lock_state();
    // SAFETY: `surfaces` is non-null and points to `n` writable `VASurfaceID` slots.
    let out = unsafe { std::slice::from_raw_parts_mut(surfaces, n) };
    for (slot, state) in out.iter_mut().zip(states) {
        let id = st.alloc_id();
        st.surfaces.insert(
            id,
            Surface {
                width,
                height,
                rt_format: format,
                state,
            },
        );
        *slot = id;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_create_surfaces(
    ctx: sys::VADriverContextP,
    w: c_int,
    h: c_int,
    format: c_int,
    num_surfaces: c_int,
    surfaces: *mut sys::VASurfaceID,
) -> sys::VAStatus {
    if w <= 0 || h <= 0 || num_surfaces < 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Forwarding validated parameters to `va_create_surfaces2`.
    unsafe {
        va_create_surfaces2(
            ctx,
            format as c_uint,
            w as c_uint,
            h as c_uint,
            surfaces,
            num_surfaces as c_uint,
            ptr::null_mut(),
            0,
        )
    }
}

pub(crate) unsafe extern "C" fn va_destroy_surfaces(
    ctx: sys::VADriverContextP,
    list: *mut sys::VASurfaceID,
    num: c_int,
) -> sys::VAStatus {
    if list.is_null() || num <= 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    // SAFETY: `list` is non-null and points to `num` surface IDs.
    let ids = unsafe { std::slice::from_raw_parts(list, num as usize) };
    for &id in ids {
        st.release_surface_capture(id);
        st.surfaces.remove(&id);
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
