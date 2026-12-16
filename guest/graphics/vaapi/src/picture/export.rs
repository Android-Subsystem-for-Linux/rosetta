//! VA-API DRM PRIME 2 surface handle export (`vaExportSurfaceHandle`).

use super::{DEFAULT_SYNC_TIMEOUT, sync_surface};
use crate::{
    driver::{CapturePinGuard, Driver, SurfState, get_driver, lock_decoder},
    sys,
    v4l2::V4l2Frame,
};
use rustix::{
    fd::{IntoRawFd, OwnedFd},
    fs::{MemfdFlags, ftruncate, memfd_create},
};
use std::{ffi::c_void, sync::Arc};

fn export_surface_dmabuf(
    d: &Driver,
    surface_id: sys::VASurfaceID,
) -> Result<(OwnedFd, V4l2Frame), sys::VAStatus> {
    let probe = {
        let st = d.lock_state();
        let Some(s) = st.surfaces.get(&surface_id) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        if matches!(s.state, SurfState::Idle { .. }) {
            Some((s.rt_format, s.width, s.height))
        } else {
            None
        }
    };
    if let Some((rt_format, width, height)) = probe {
        // Format-probing clients (e.g. mpv --vo=dmabuf-wayland) export freshly created
        // idle surfaces before decoding any frame to inspect DRM_PRIME_2 plane layouts.
        let p010 = rt_format == sys::VA_RT_FORMAT_YUV420_10;
        let w = width.max(16);
        let h = height.max(16);
        let stride = w
            .checked_mul(if p010 { 2 } else { 1 })
            .ok_or(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus)?;
        let uv_off = stride
            .checked_mul(h)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus)?;
        let sz = stride
            .checked_mul(h.div_ceil(2))
            .and_then(|uv| uv_off.checked_add(uv))
            .ok_or(sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus)?;

        let fd = memfd_create(c"asl-va-probe", MemfdFlags::CLOEXEC)
            .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
        ftruncate(&fd, u64::from(sz))
            .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
        return Ok((
            fd,
            V4l2Frame {
                cap_index: 0,
                pts_us: 0,
                width: w,
                height: h,
                stride_y: stride,
                stride_uv: stride,
                uv_offset: uv_off,
                sizeimage: sz,
                crop_w: w,
                crop_h: h,
                fourcc: if p010 {
                    sys::ASL_V4L2_PIX_FMT_P010
                } else {
                    sys::ASL_V4L2_PIX_FMT_NV12
                },
            },
        ));
    }

    let sync_st = sync_surface(d, surface_id, Some(DEFAULT_SYNC_TIMEOUT));
    if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
        return Err(sync_st);
    }
    let (f, owner_ctx, dec) = {
        let mut st = d.lock_state();
        let Some((f, owner_ctx)) = st.surfaces.get(&surface_id).and_then(|s| match s.state {
            SurfState::Ready { owner_ctx, frame } => Some((frame, owner_ctx)),
            _ => None,
        }) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        let Some(dec) = st
            .contexts
            .get(&owner_ctx)
            .and_then(|c| c.dec.as_ref())
            .map(Arc::clone)
        else {
            return Err(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus);
        };
        st.pin_capture(owner_ctx, f.cap_index);
        (f, owner_ctx, dec)
    };
    let _pin_guard = CapturePinGuard::new(d, owner_ctx, f.cap_index);
    let fd = lock_decoder(&dec)
        .export_capture_dmabuf(f.cap_index)
        .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
    Ok((fd, f))
}

fn fill_drm_prime_descriptor(
    desc: &mut sys::VADRMPRIMESurfaceDescriptor,
    dmabuf_fd: OwnedFd,
    f: &V4l2Frame,
    flags: u32,
) {
    let is_p010 = f.fourcc == sys::ASL_V4L2_PIX_FMT_P010;
    // SAFETY: `VADRMPRIMESurfaceDescriptor` is a POD struct where all-zero is valid.
    *desc = unsafe { std::mem::zeroed() };
    desc.fourcc = if is_p010 {
        sys::VA_FOURCC_P010
    } else {
        sys::VA_FOURCC_NV12
    };
    desc.width = if f.crop_w != 0 { f.crop_w } else { f.width };
    desc.height = if f.crop_h != 0 { f.crop_h } else { f.height };
    desc.num_objects = 1;
    desc.objects[0].fd = dmabuf_fd.into_raw_fd();
    desc.objects[0].size = f.sizeimage;
    desc.objects[0].drm_format_modifier = 0;

    if (flags & sys::VA_EXPORT_SURFACE_SEPARATE_LAYERS) != 0 {
        desc.num_layers = 2;
        desc.layers[0].drm_format = if is_p010 {
            sys::ASL_DRM_FORMAT_R16
        } else {
            sys::ASL_DRM_FORMAT_R8
        };
        desc.layers[0].num_planes = 1;
        desc.layers[0].object_index[0] = 0;
        desc.layers[0].offset[0] = 0;
        desc.layers[0].pitch[0] = f.stride_y;

        desc.layers[1].drm_format = if is_p010 {
            sys::ASL_DRM_FORMAT_GR1616
        } else {
            sys::ASL_DRM_FORMAT_GR88
        };
        desc.layers[1].num_planes = 1;
        desc.layers[1].object_index[0] = 0;
        desc.layers[1].offset[0] = f.uv_offset;
        desc.layers[1].pitch[0] = f.stride_uv;
    } else {
        desc.num_layers = 1;
        desc.layers[0].drm_format = if is_p010 {
            sys::ASL_DRM_FORMAT_P010
        } else {
            sys::ASL_DRM_FORMAT_NV12
        };
        desc.layers[0].num_planes = 2;
        desc.layers[0].object_index[0] = 0;
        desc.layers[0].offset[0] = 0;
        desc.layers[0].pitch[0] = f.stride_y;
        desc.layers[0].object_index[1] = 0;
        desc.layers[0].offset[1] = f.uv_offset;
        desc.layers[0].pitch[1] = f.stride_uv;
    }
}

pub(crate) unsafe extern "C" fn va_export_surface_handle(
    ctx: sys::VADriverContextP,
    surface_id: sys::VASurfaceID,
    mem_type: u32,
    flags: u32,
    descriptor: *mut c_void,
) -> sys::VAStatus {
    if mem_type != sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 || descriptor.is_null() {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let (dmabuf_fd, f) = match export_surface_dmabuf(d, surface_id) {
        Ok(pair) => pair,
        Err(status) => return status,
    };
    // SAFETY: `descriptor` is non-null and points to a `VADRMPRIMESurfaceDescriptor` per `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`.
    let desc = unsafe { &mut *descriptor.cast::<sys::VADRMPRIMESurfaceDescriptor>() };
    fill_drm_prime_descriptor(desc, dmabuf_fd, &f, flags);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
