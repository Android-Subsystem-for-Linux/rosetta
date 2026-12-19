//! `vaGetImage` (dma-buf & CPU surface readback) and `vaPutImage` (CPU NV12/RGB32 upload).

use super::{ImageLayout, compute_image_layout};
use crate::{
    driver::{CapturePinGuard, CpuSurface, Driver, DriverState, SurfState, Surface, get_driver},
    encode_params::align_even,
    picture::{DEFAULT_SYNC_TIMEOUT, sync_surface},
    pixel::{PlaneRegion, copy_nv12_region, copy_packed32_region},
    surface::va_or_drm_fourcc_to_v4l2,
    sys,
    v4l2::{V4l2Frame, dmabuf_sync},
};
use asl_drm_uapi::RawMmap;
use rustix::{
    fd::{AsFd, OwnedFd},
    io::Errno,
    mm::ProtFlags,
};
use std::{
    ffi::{c_int, c_uint},
    sync::Arc,
};

struct ReadbackTarget<'a> {
    _pin_guard: CapturePinGuard<'a>,
    dmabuf_fd: OwnedFd,
    frame: V4l2Frame,
    img_w: u32,
    img_h: u32,
    dst_buf_id: sys::VABufferID,
}

fn prepare_image_readback<'a>(
    d: &'a Driver,
    surface: sys::VASurfaceID,
    image_id: sys::VAImageID,
) -> Result<ReadbackTarget<'a>, sys::VAStatus> {
    {
        let st = d.lock_state();
        if !st.surfaces.contains_key(&surface) {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        }
        if !st.images.contains_key(&image_id) {
            return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus);
        }
    }
    let sync_st = sync_surface(d, surface, Some(DEFAULT_SYNC_TIMEOUT));
    if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
        return Err(sync_st);
    }
    let (frame, owner_ctx, img_w, img_h, dst_buf_id, dec) = {
        let mut st = d.lock_state();
        let Some((frame, owner_ctx)) = st.surfaces.get(&surface).and_then(|s| match s.state {
            SurfState::Ready { owner_ctx, frame } => Some((frame, owner_ctx)),
            _ => None,
        }) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        let Some(img) = st.images.get(&image_id) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus);
        };
        let expected_va_fourcc = if frame.fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
            sys::VA_FOURCC_P010
        } else {
            sys::VA_FOURCC_NV12
        };
        if img.format.fourcc != expected_va_fourcc {
            return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
        }
        let (img_w, img_h, dst_buf_id) = (img.width, img.height, img.buf_id);
        if !st.buffers.contains_key(&dst_buf_id) {
            return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
        }
        let Some(dec) = st
            .contexts
            .get(&owner_ctx)
            .and_then(|c| c.dec.as_ref().map(Arc::clone))
        else {
            return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
        };
        st.pin_capture(owner_ctx, frame.cap_index);
        (frame, owner_ctx, img_w, img_h, dst_buf_id, dec)
    };
    let pin_guard = CapturePinGuard::new(d, owner_ctx, frame.cap_index);
    let Ok(dmabuf_fd) = dec.export_capture_dmabuf(frame.cap_index) else {
        return Err(sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus);
    };
    Ok(ReadbackTarget {
        _pin_guard: pin_guard,
        dmabuf_fd,
        frame,
        img_w,
        img_h,
        dst_buf_id,
    })
}

fn copy_readback_planes(
    src: &[u8],
    dst: &mut [u8],
    f: &V4l2Frame,
    rect: (u32, u32, u32, u32),
    img_dims: (u32, u32),
) {
    let (ux, uy, width, height) = rect;
    let (img_w, img_h) = img_dims;
    let copy_w = width.min(img_w).min(f.width.saturating_sub(ux));
    let copy_h = height.min(img_h).min(f.height.saturating_sub(uy));
    let bpp = if f.fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
        2usize
    } else {
        1usize
    };
    let dst_pitch = (img_w as usize) * bpp;
    let row_bytes = (copy_w as usize) * bpp;
    let x_bytes = (ux as usize) * bpp;
    let uv_x_bytes = ((ux & !1) as usize) * bpp;

    for r in 0..(copy_h as usize) {
        let s_off = (uy as usize + r) * (f.stride_y as usize) + x_bytes;
        let d_off = r * dst_pitch;
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
    let dst_uv_base = dst_pitch * (img_h as usize);
    let src_uv_base = f.uv_offset as usize;
    for r in 0..((copy_h / 2) as usize) {
        let s_off = src_uv_base + ((uy / 2) as usize + r) * (f.stride_uv as usize) + uv_x_bytes;
        let d_off = dst_uv_base + r * dst_pitch;
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
}

fn try_get_cpu_uploaded_image(
    d: &Driver,
    surface: sys::VASurfaceID,
    rect: (u32, u32, u32, u32),
    image_id: sys::VAImageID,
) -> Option<sys::VAStatus> {
    let mut st = d.lock_state();
    let cpu = match st.surfaces.get(&surface)?.state {
        SurfState::CpuUploaded(ref c) => Arc::clone(c),
        _ => return None,
    };
    let Some(img) = st.images.get(&image_id) else {
        return Some(sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus);
    };
    if img.format.fourcc != cpu.va_fourcc {
        return Some(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    }
    let (img_w, img_h, dst_buf_id) = (img.width, img.height, img.buf_id);
    let Some(dst_buf) = st.buffers.get_mut(&dst_buf_id) else {
        return Some(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    };
    let (ux, uy, width, height) = rect;
    let region = PlaneRegion {
        src_x: ux as usize,
        src_y: uy as usize,
        dst_x: 0,
        dst_y: 0,
        width: width.min(img_w).min(cpu.width.saturating_sub(ux)) as usize,
        height: height.min(img_h).min(cpu.height.saturating_sub(uy)) as usize,
    };
    if cpu.va_fourcc == sys::VA_FOURCC_NV12 {
        copy_nv12_region(
            &cpu.data,
            cpu.stride_y as usize,
            cpu.uv_offset as usize,
            &mut dst_buf.data,
            img_w as usize,
            (img_w as usize) * (img_h as usize),
            region,
        );
    } else {
        copy_packed32_region(
            &cpu.data,
            cpu.stride_y as usize,
            &mut dst_buf.data,
            (img_w as usize) * 4,
            region,
        );
    }
    Some(sys::VA_STATUS_SUCCESS as sys::VAStatus)
}

pub(crate) unsafe extern "C" fn va_get_image(
    ctx: sys::VADriverContextP,
    surface: sys::VASurfaceID,
    x: c_int,
    y: c_int,
    width: c_uint,
    height: c_uint,
    image_id: sys::VAImageID,
) -> sys::VAStatus {
    if x < 0 || y < 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if let Some(status) =
        try_get_cpu_uploaded_image(d, surface, (x as u32, y as u32, width, height), image_id)
    {
        return status;
    }
    let target = match prepare_image_readback(d, surface, image_id) {
        Ok(t) => t,
        Err(status) => return status,
    };

    let map_len = (target.frame.uv_offset as usize)
        .saturating_add(
            (target.frame.stride_uv as usize)
                .saturating_mul((target.frame.height.div_ceil(2)) as usize),
        )
        .max(target.frame.sizeimage as usize);
    if map_len == 0 {
        return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
    }
    // SAFETY: `dmabuf_fd` is a valid exported dma-buf FD of at least `map_len` bytes.
    let Ok(mapped) =
        (unsafe { RawMmap::map_shared(target.dmabuf_fd.as_fd(), map_len, ProtFlags::READ, 0) })
    else {
        return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
    };

    let sync_ok = match dmabuf_sync(
        &target.dmabuf_fd,
        u64::from(sys::DMA_BUF_SYNC_START | sys::DMA_BUF_SYNC_READ),
    ) {
        Ok(()) => true,
        Err(Errno::NOTTY | Errno::INVAL) => false,
        Err(_) => return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus,
    };

    let status = {
        let mut st = d.lock_state();
        if let Some(dst_buf) = st.buffers.get_mut(&target.dst_buf_id) {
            // SAFETY: `mapped` is readable for `map_len` bytes while synced for CPU read.
            let src = unsafe { std::slice::from_raw_parts(mapped.as_u8_ptr(), mapped.len()) };
            copy_readback_planes(
                src,
                &mut dst_buf.data,
                &target.frame,
                (x as u32, y as u32, width, height),
                (target.img_w, target.img_h),
            );
            sys::VA_STATUS_SUCCESS as sys::VAStatus
        } else {
            sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus
        }
    };

    if sync_ok {
        let _ = dmabuf_sync(
            &target.dmabuf_fd,
            u64::from(sys::DMA_BUF_SYNC_END | sys::DMA_BUF_SYNC_READ),
        );
    }
    status
}

fn ensure_cpu_surface_backing<'a>(
    surf: &'a mut Surface,
    va_fourcc: u32,
    v4l2_fourcc: u32,
    layout: &ImageLayout,
) -> Result<&'a mut CpuSurface, sys::VAStatus> {
    let reuse_ok = matches!(
        &surf.state,
        SurfState::CpuUploaded(c)
            if c.va_fourcc == va_fourcc
                && c.width == layout.w
                && c.height == layout.h
                && c.data.len() == layout.total as usize
    );
    if !reuse_ok {
        let mut data = Vec::new();
        if data.try_reserve_exact(layout.total as usize).is_err() {
            return Err(sys::VA_STATUS_ERROR_ALLOCATION_FAILED as sys::VAStatus);
        }
        data.resize(layout.total as usize, 0u8);
        surf.state = SurfState::CpuUploaded(Arc::new(CpuSurface {
            width: layout.w,
            height: layout.h,
            va_fourcc,
            v4l2_fourcc,
            stride_y: layout.pitches[0],
            stride_uv: layout.pitches[1],
            uv_offset: layout.offsets[1],
            data,
        }));
    }
    match &mut surf.state {
        SurfState::CpuUploaded(arc) => Ok(Arc::make_mut(arc)),
        _ => Err(sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus),
    }
}

struct PutImagePlan {
    img_buf_id: sys::VABufferID,
    img_w: u32,
    img_h: u32,
    va_fourcc: u32,
    v4l2_fourcc: u32,
    dst_layout: ImageLayout,
    region: PlaneRegion,
}

fn plan_put_image(
    st: &DriverState,
    surface_id: sys::VASurfaceID,
    image_id: sys::VAImageID,
    src_rect: (u32, u32, u32, u32),
    dst_rect: (u32, u32, u32, u32),
) -> Result<PutImagePlan, sys::VAStatus> {
    let Some((surf_w, surf_h)) = st.surfaces.get(&surface_id).map(|s| (s.width, s.height)) else {
        return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
    };
    let Some((img_buf_id, img_fourcc, img_w, img_h)) = st
        .images
        .get(&image_id)
        .map(|i| (i.buf_id, i.format.fourcc, i.width, i.height))
    else {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus);
    };
    if !matches!(
        img_fourcc,
        sys::VA_FOURCC_NV12
            | sys::VA_FOURCC_BGRA
            | sys::VA_FOURCC_BGRX
            | sys::VA_FOURCC_RGBA
            | sys::VA_FOURCC_RGBX
    ) {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    }
    let Some((va_fourcc, v4l2_fourcc)) = va_or_drm_fourcc_to_v4l2(img_fourcc, 0) else {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    };
    if !st.buffers.contains_key(&img_buf_id) {
        return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    }
    let Some(dst_layout) = compute_image_layout(
        va_fourcc,
        align_even(surf_w.max(16)),
        align_even(surf_h.max(16)),
    ) else {
        return Err(sys::VA_STATUS_ERROR_ALLOCATION_FAILED as sys::VAStatus);
    };
    let (sx, sy, sw, sh) = src_rect;
    let (dx, dy, dw, dh) = dst_rect;
    let region = PlaneRegion {
        src_x: sx as usize,
        src_y: sy as usize,
        dst_x: dx as usize,
        dst_y: dy as usize,
        width: sw
            .min(dw)
            .min(img_w.saturating_sub(sx))
            .min(dst_layout.w.saturating_sub(dx)) as usize,
        height: sh
            .min(dh)
            .min(img_h.saturating_sub(sy))
            .min(dst_layout.h.saturating_sub(dy)) as usize,
    };
    Ok(PutImagePlan {
        img_buf_id,
        img_w,
        img_h,
        va_fourcc,
        v4l2_fourcc,
        dst_layout,
        region,
    })
}

fn put_image_into_surface(
    st: &mut DriverState,
    surface_id: sys::VASurfaceID,
    image_id: sys::VAImageID,
    src_rect: (u32, u32, u32, u32),
    dst_rect: (u32, u32, u32, u32),
) -> sys::VAStatus {
    let plan = match plan_put_image(st, surface_id, image_id, src_rect, dst_rect) {
        Ok(p) => p,
        Err(status) => return status,
    };
    st.release_surface_capture(surface_id);
    let DriverState {
        surfaces, buffers, ..
    } = st;
    let Some(surf) = surfaces.get_mut(&surface_id) else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };
    let Some(src_buf) = buffers.get(&plan.img_buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    let cpu = match ensure_cpu_surface_backing(
        surf,
        plan.va_fourcc,
        plan.v4l2_fourcc,
        &plan.dst_layout,
    ) {
        Ok(c) => c,
        Err(status) => return status,
    };
    if plan.va_fourcc == sys::VA_FOURCC_NV12 {
        copy_nv12_region(
            &src_buf.data,
            plan.img_w as usize,
            (plan.img_w as usize) * (plan.img_h as usize),
            &mut cpu.data,
            cpu.stride_y as usize,
            cpu.uv_offset as usize,
            plan.region,
        );
    } else {
        copy_packed32_region(
            &src_buf.data,
            (plan.img_w as usize) * 4,
            &mut cpu.data,
            cpu.stride_y as usize,
            plan.region,
        );
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

#[allow(
    clippy::too_many_arguments,
    reason = "VA-API `vaPutImage` C ABI vtable entry requires exact 11-parameter signature"
)]
pub(crate) unsafe extern "C" fn va_put_image(
    ctx: sys::VADriverContextP,
    surface_id: sys::VASurfaceID,
    image_id: sys::VAImageID,
    src_x: c_int,
    src_y: c_int,
    src_width: c_uint,
    src_height: c_uint,
    dest_x: c_int,
    dest_y: c_int,
    dest_width: c_uint,
    dest_height: c_uint,
) -> sys::VAStatus {
    if src_x < 0 || src_y < 0 || dest_x < 0 || dest_y < 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    put_image_into_surface(
        &mut st,
        surface_id,
        image_id,
        (src_x as u32, src_y as u32, src_width, src_height),
        (dest_x as u32, dest_y as u32, dest_width, dest_height),
    )
}
