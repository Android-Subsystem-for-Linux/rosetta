//! Picture submission, V4L2 sync, and zero-copy DRM PRIME 2 surface export.

use crate::{
    bitstream::skip_start_code,
    driver::{DriverState, SurfState, get_driver, profile_to_v4l2_fourcc},
    h264, hevc, sys,
    v4l2::{DequeueResult, V4l2Decoder, V4l2Frame},
};
use rustix::{
    fd::IntoRawFd,
    fs::{MemfdFlags, ftruncate, memfd_create},
};
use std::ffi::{c_int, c_void};

fn bind_dequeued_frame(st: &mut DriverState, ctx_id: sys::VAContextID, f: V4l2Frame) -> bool {
    let matched_id = st
        .surfaces
        .iter()
        .find(|(_, s)| {
            s.owner_ctx == Some(ctx_id)
                && s.state == SurfState::Decoding
                && s.pending_pts == f.pts_us
        })
        .map(|(&id, _)| id)
        .or_else(|| {
            let sid = (f.pts_us & 0xff_ffff) as sys::VASurfaceID;
            st.surfaces
                .get(&sid)
                .filter(|s| s.owner_ctx == Some(ctx_id))
                .map(|_| sid)
        });

    if let Some(sid) = matched_id {
        st.release_surface_capture(sid);
        if let Some(s) = st.surfaces.get_mut(&sid) {
            s.frame = Some(f);
            s.state = SurfState::Ready;
            return true;
        }
    }
    if let Some(dec) = st.contexts.get(&ctx_id).and_then(|c| c.dec.as_ref()) {
        let _ = dec.requeue_capture(f.cap_index);
    }
    false
}

fn poll_ready_captures(st: &mut DriverState, ctx_id: sys::VAContextID, mut timeout_ms: u64) {
    loop {
        let res = match st.contexts.get_mut(&ctx_id).and_then(|c| c.dec.as_mut()) {
            Some(dec) => dec.dequeue_frame(timeout_ms),
            None => break,
        };
        match res {
            DequeueResult::Frame(f) => {
                bind_dequeued_frame(st, ctx_id, f);
                timeout_ms = 0;
            }
            _ => break,
        }
    }
}

fn append_annexb_slice(dst: &mut Vec<u8>, src: &[u8]) {
    if skip_start_code(src) == 0 {
        dst.extend_from_slice(&[0, 0, 0, 1]);
    }
    dst.extend_from_slice(src);
}

fn read_pod<T: Copy>(data: &[u8]) -> Option<T> {
    if data.len() < std::mem::size_of::<T>() {
        return None;
    }
    // SAFETY: `data` has at least `size_of::<T>()` bytes and `T` is a plain-old-data libva C struct.
    Some(unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<T>()) })
}

fn pack_h264_frame(st: &mut DriverState, ctx_id: sys::VAContextID) -> Result<bool, sys::VAStatus> {
    let (profile, width, height, pic_bufs) = {
        let c = st
            .contexts
            .get(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        (c.profile, c.width, c.height, c.pic_bufs.clone())
    };

    let mut pic: Option<sys::VAPictureParameterBufferH264> = None;
    let mut iq: Option<sys::VAIQMatrixBufferH264> = None;
    let mut first_sp: Option<sys::VASliceParameterBufferH264> = None;
    let mut first_slice_id: Option<sys::VABufferID> = None;

    for &bid in &pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        match b.buf_type {
            sys::VAPictureParameterBufferType
                if (b.elem_size as usize)
                    >= std::mem::size_of::<sys::VAPictureParameterBufferH264>() =>
            {
                pic = read_pod(&b.data);
            }
            sys::VAIQMatrixBufferType
                if (b.elem_size as usize) >= std::mem::size_of::<sys::VAIQMatrixBufferH264>() =>
            {
                iq = read_pod(&b.data);
            }
            sys::VASliceParameterBufferType
                if first_sp.is_none()
                    && (b.elem_size as usize)
                        >= std::mem::size_of::<sys::VASliceParameterBufferH264>() =>
            {
                first_sp = read_pod(&b.data);
            }
            sys::VASliceDataBufferType if first_slice_id.is_none() => {
                first_slice_id = Some(bid);
            }
            _ => {}
        }
    }

    let pic = pic.ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    let first_buf = first_slice_id
        .and_then(|id| st.buffers.get(&id))
        .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    let first_len = (first_buf.elem_size as usize).saturating_mul(first_buf.num_elements as usize);
    let first_slice = first_buf.data.get(..first_len).unwrap_or(&[]);
    if first_slice.is_empty() {
        return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    }

    let probe = if let Some(sp) = first_sp
        && (sp.slice_data_offset as usize) < first_slice.len()
    {
        let start = sp.slice_data_offset as usize;
        let end = if sp.slice_data_size > 0 {
            (start + sp.slice_data_size as usize).min(first_slice.len())
        } else {
            first_slice.len()
        };
        &first_slice[start..end]
    } else {
        first_slice
    };

    let (pps_id, nal_type) = h264::parse_slice_pps_id(probe);
    let keyframe = nal_type == 5;

    let (def_l0, def_l1) = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        if let Some(sp) = first_sp {
            let stype = sp.slice_type % 5;
            if stype == 0 || stype == 3 {
                c.last_def_l0 = sp.num_ref_idx_l0_active_minus1;
            } else if stype == 1 {
                c.last_def_l0 = sp.num_ref_idx_l0_active_minus1;
                c.last_def_l1 = sp.num_ref_idx_l1_active_minus1;
            }
        }
        (c.last_def_l0, c.last_def_l1)
    };

    let sps = h264::build_sps(profile, &pic, width, height);
    let pps = h264::build_pps(profile, &pic, iq.as_ref(), pps_id, def_l0, def_l1);
    if sps.is_empty() || pps.is_empty() {
        return Err(sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus);
    }

    let mut staging = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        let mut s = std::mem::take(&mut c.staging);
        s.clear();
        let emit_sps = sps != c.last_sps || keyframe;
        if emit_sps {
            s.extend_from_slice(&sps);
            c.last_sps = sps;
        }
        if emit_sps || pps != c.last_pps {
            s.extend_from_slice(&pps);
            c.last_pps = pps;
        }
        s
    };

    let mut pending_sp_id: Option<sys::VABufferID> = None;
    for &bid in &pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        if b.buf_type == sys::VASliceParameterBufferType {
            pending_sp_id = Some(bid);
        } else if b.buf_type == sys::VASliceDataBufferType {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            let slice_data = b.data.get(..total).unwrap_or(&[]);
            if let Some(sp_buf) = pending_sp_id.take().and_then(|id| st.buffers.get(&id))
                && (sp_buf.elem_size as usize)
                    >= std::mem::size_of::<sys::VASliceParameterBufferH264>()
            {
                let stride = sp_buf.elem_size as usize;
                for j in 0..(sp_buf.num_elements as usize) {
                    if let Some(sp) = sp_buf
                        .data
                        .get(j * stride..)
                        .and_then(read_pod::<sys::VASliceParameterBufferH264>)
                    {
                        let off = sp.slice_data_offset as usize;
                        let sz = sp.slice_data_size as usize;
                        if sz > 0 && off.saturating_add(sz) <= slice_data.len() {
                            append_annexb_slice(&mut staging, &slice_data[off..off + sz]);
                        }
                    }
                }
            } else if !slice_data.is_empty() {
                append_annexb_slice(&mut staging, slice_data);
            }
        }
    }

    let ok = !staging.is_empty();
    if let Some(c) = st.contexts.get_mut(&ctx_id) {
        c.staging = staging;
    }
    if ok {
        Ok(keyframe)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

fn pack_hevc_frame(st: &mut DriverState, ctx_id: sys::VAContextID) -> Result<bool, sys::VAStatus> {
    let (profile, width, height, pic_bufs) = {
        let c = st
            .contexts
            .get(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        (c.profile, c.width, c.height, c.pic_bufs.clone())
    };

    let mut pic: Option<sys::VAPictureParameterBufferHEVC> = None;
    let mut first_sp: Option<sys::VASliceParameterBufferHEVC> = None;
    let mut first_slice_id: Option<sys::VABufferID> = None;

    for &bid in &pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        match b.buf_type {
            sys::VAPictureParameterBufferType
                if (b.elem_size as usize)
                    >= std::mem::size_of::<sys::VAPictureParameterBufferHEVC>() =>
            {
                pic = read_pod(&b.data);
            }
            sys::VASliceParameterBufferType
                if first_sp.is_none()
                    && (b.elem_size as usize)
                        >= std::mem::size_of::<sys::VASliceParameterBufferHEVC>() =>
            {
                first_sp = read_pod(&b.data);
            }
            sys::VASliceDataBufferType if first_slice_id.is_none() => {
                first_slice_id = Some(bid);
            }
            _ => {}
        }
    }

    let pic = pic.ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    let first_buf = first_slice_id
        .and_then(|id| st.buffers.get(&id))
        .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    let first_len = (first_buf.elem_size as usize).saturating_mul(first_buf.num_elements as usize);
    let first_slice = first_buf.data.get(..first_len).unwrap_or(&[]);
    if first_slice.is_empty() {
        return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    }

    let probe = if let Some(sp) = first_sp
        && (sp.slice_data_offset as usize) < first_slice.len()
    {
        let start = sp.slice_data_offset as usize;
        let end = if sp.slice_data_size > 0 {
            (start + sp.slice_data_size as usize).min(first_slice.len())
        } else {
            first_slice.len()
        };
        &first_slice[start..end]
    } else {
        first_slice
    };

    let (pps_id, nut) = hevc::parse_slice_pps_id(probe);
    let keyframe = (16..=21).contains(&nut);

    let vps = hevc::build_vps(profile, &pic);
    let sps = hevc::build_sps(profile, &pic, width, height);
    let pps = hevc::build_pps(&pic, pps_id);
    if vps.is_empty() || sps.is_empty() || pps.is_empty() {
        return Err(sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus);
    }

    let mut staging = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        let mut s = std::mem::take(&mut c.staging);
        s.clear();
        let emit_vsps = vps != c.last_vps || sps != c.last_sps || keyframe;
        if emit_vsps {
            s.extend_from_slice(&vps);
            s.extend_from_slice(&sps);
            c.last_vps = vps;
            c.last_sps = sps;
        }
        if emit_vsps || pps != c.last_pps {
            s.extend_from_slice(&pps);
            c.last_pps = pps;
        }
        s
    };

    let mut pending_sp_id: Option<sys::VABufferID> = None;
    for &bid in &pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        if b.buf_type == sys::VASliceParameterBufferType {
            pending_sp_id = Some(bid);
        } else if b.buf_type == sys::VASliceDataBufferType {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            let slice_data = b.data.get(..total).unwrap_or(&[]);
            if let Some(sp_buf) = pending_sp_id.take().and_then(|id| st.buffers.get(&id))
                && (sp_buf.elem_size as usize)
                    >= std::mem::size_of::<sys::VASliceParameterBufferHEVC>()
            {
                let stride = sp_buf.elem_size as usize;
                for j in 0..(sp_buf.num_elements as usize) {
                    if let Some(sp) = sp_buf
                        .data
                        .get(j * stride..)
                        .and_then(read_pod::<sys::VASliceParameterBufferHEVC>)
                    {
                        let off = sp.slice_data_offset as usize;
                        let sz = sp.slice_data_size as usize;
                        if sz > 0 && off.saturating_add(sz) <= slice_data.len() {
                            append_annexb_slice(&mut staging, &slice_data[off..off + sz]);
                        }
                    }
                }
            } else if !slice_data.is_empty() {
                append_annexb_slice(&mut staging, slice_data);
            }
        }
    }

    let ok = !staging.is_empty();
    if let Some(c) = st.contexts.get_mut(&ctx_id) {
        c.staging = staging;
    }
    if ok {
        Ok(keyframe)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

fn pack_passthrough_frame(
    st: &mut DriverState,
    ctx_id: sys::VAContextID,
) -> Result<bool, sys::VAStatus> {
    let (pic_bufs, mut staging) = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        let mut s = std::mem::take(&mut c.staging);
        s.clear();
        (c.pic_bufs.clone(), s)
    };
    for &bid in &pic_bufs {
        if let Some(b) = st.buffers.get(&bid)
            && b.buf_type == sys::VASliceDataBufferType
        {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            if let Some(slice) = b.data.get(..total) {
                staging.extend_from_slice(slice);
            }
        }
    }
    let ok = !staging.is_empty();
    if let Some(c) = st.contexts.get_mut(&ctx_id) {
        c.staging = staging;
    }
    if ok {
        Ok(false)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

pub unsafe extern "C" fn va_begin_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    if !st.contexts.contains_key(&context) {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    if !st.surfaces.contains_key(&target) {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    }
    st.release_surface_capture(target);
    if let Some(s) = st.surfaces.get_mut(&target) {
        s.owner_ctx = Some(context);
        s.state = SurfState::Idle;
    }
    if let Some(c) = st.contexts.get_mut(&context) {
        c.cur_target = Some(target);
        c.pic_bufs.clear();
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_render_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
    buffers: *mut sys::VABufferID,
    num_buffers: c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `buffers` array of length `num_buffers`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some(c) = st.contexts.get_mut(&context) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if !buffers.is_null() && num_buffers > 0 {
        // SAFETY: `buffers` points to `num_buffers` valid buffer IDs.
        let slice = unsafe { std::slice::from_raw_parts(buffers, num_buffers as usize) };
        c.pic_bufs.extend_from_slice(slice);
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_end_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let (target_id, out_fcc) = {
        let Some(c) = st.contexts.get_mut(&context) else {
            return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
        };
        let Some(target) = c.cur_target else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        let out_fcc = profile_to_v4l2_fourcc(c.profile);
        if c.dec.is_none() {
            let cap_fcc = if c.rt_format == sys::VA_RT_FORMAT_YUV420_10 {
                sys::ASL_V4L2_PIX_FMT_P010
            } else {
                sys::ASL_V4L2_PIX_FMT_NV12
            };
            let Ok(dec) = V4l2Decoder::open(out_fcc, cap_fcc, c.width, c.height, c.num_targets + 8)
            else {
                return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
            };
            c.dec = Some(dec);
        }
        (target, out_fcc)
    };
    if !st.surfaces.contains_key(&target_id) {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    }

    let pack_res = if out_fcc == sys::ASL_V4L2_PIX_FMT_H264 {
        pack_h264_frame(&mut st, context)
    } else if out_fcc == sys::ASL_V4L2_PIX_FMT_HEVC {
        pack_hevc_frame(&mut st, context)
    } else {
        pack_passthrough_frame(&mut st, context)
    };
    if let Some(c) = st.contexts.get_mut(&context) {
        c.pic_bufs.clear();
    }
    let keyframe = match pack_res {
        Ok(k) => k,
        Err(status) => return status,
    };

    let pts = {
        let c = st.contexts.get_mut(&context).unwrap();
        c.submit_gen = c.submit_gen.wrapping_add(1);
        (i64::from(c.submit_gen) << 24) | i64::from(target_id & 0xff_ffff)
    };
    if let Some(s) = st.surfaces.get_mut(&target_id) {
        s.pending_pts = pts;
        s.state = SurfState::Decoding;
    }

    let submit_ok = {
        let c = st.contexts.get_mut(&context).unwrap();
        let data = &c.staging;
        c.dec
            .as_mut()
            .is_some_and(|dec| dec.submit_frame(data, pts, keyframe).is_ok())
    };
    if !submit_ok {
        if let Some(s) = st.surfaces.get_mut(&target_id) {
            s.state = SurfState::Idle;
        }
        return sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus;
    }

    poll_ready_captures(&mut st, context, 0);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub fn sync_surface_locked(st: &mut DriverState, surface_id: sys::VASurfaceID) -> sys::VAStatus {
    let ctx_id = {
        let Some(s) = st.surfaces.get(&surface_id) else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        if s.state == SurfState::Ready || s.state == SurfState::Idle {
            return sys::VA_STATUS_SUCCESS as sys::VAStatus;
        }
        let Some(cid) = s.owner_ctx else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        if st.contexts.get(&cid).and_then(|c| c.dec.as_ref()).is_none() {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        }
        cid
    };

    let mut idle_polls = 0u32;
    let mut drained = false;
    while st
        .surfaces
        .get(&surface_id)
        .is_some_and(|s| s.state == SurfState::Decoding)
    {
        let res = match st.contexts.get_mut(&ctx_id).and_then(|c| c.dec.as_mut()) {
            Some(dec) => dec.dequeue_frame(50),
            None => break,
        };
        match res {
            DequeueResult::Frame(f) => {
                bind_dequeued_frame(st, ctx_id, f);
                idle_polls = 0;
            }
            DequeueResult::EosOrError => break,
            DequeueResult::WouldBlock => {
                idle_polls += 1;
                if !drained && idle_polls >= 8 {
                    if let Some(dec) = st.contexts.get_mut(&ctx_id).and_then(|c| c.dec.as_mut()) {
                        let _ = dec.drain();
                    }
                    drained = true;
                }
                if idle_polls >= 60 {
                    return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus;
                }
            }
        }
    }

    if st
        .surfaces
        .get(&surface_id)
        .is_some_and(|s| s.state == SurfState::Ready)
    {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus
    }
}

pub unsafe extern "C" fn va_sync_surface(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    sync_surface_locked(&mut st, target)
}

pub unsafe extern "C" fn va_sync_surface2(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
    _timeout_ns: u64,
) -> sys::VAStatus {
    // SAFETY: Forwarding to `va_sync_surface`.
    unsafe { va_sync_surface(ctx, target) }
}

pub unsafe extern "C" fn va_query_surface_status(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
    status: *mut sys::VASurfaceStatus,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `status`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some((state, owner_ctx)) = st.surfaces.get(&target).map(|s| (s.state, s.owner_ctx)) else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };
    if state == SurfState::Decoding
        && let Some(cid) = owner_ctx
    {
        poll_ready_captures(&mut st, cid, 0);
    }
    let decoding = st
        .surfaces
        .get(&target)
        .is_some_and(|s| s.state == SurfState::Decoding);
    // SAFETY: `status` is a valid out-pointer from libva.
    unsafe {
        *status = if decoding {
            sys::VASurfaceRendering
        } else {
            sys::VASurfaceReady
        };
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_export_surface_handle(
    ctx: sys::VADriverContextP,
    surface_id: sys::VASurfaceID,
    mem_type: u32,
    flags: u32,
    descriptor: *mut c_void,
) -> sys::VAStatus {
    if mem_type != sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 || descriptor.is_null() {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE as sys::VAStatus;
    }
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };

    let (dmabuf_fd, f) = {
        let mut st = d.state.lock().unwrap();
        let Some(s) = st.surfaces.get(&surface_id) else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        if s.state == SurfState::Idle && s.frame.is_none() {
            // Format-probing clients (e.g. mpv --vo=dmabuf-wayland) export freshly created
            // idle surfaces before decoding any frame to inspect DRM_PRIME_2 plane layouts.
            let p010 = s.rt_format == sys::VA_RT_FORMAT_YUV420_10;
            let w = s.width.max(16);
            let h = s.height.max(16);
            let stride = if p010 { w * 2 } else { w };
            let uv_off = stride * h;
            let sz = uv_off + stride * h.div_ceil(2);
            drop(st);

            let Ok(fd) = memfd_create(c"asl-va-probe", MemfdFlags::CLOEXEC) else {
                return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
            };
            if ftruncate(&fd, u64::from(sz)).is_err() {
                return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
            }
            let f = V4l2Frame {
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
            };
            (fd, f)
        } else {
            let sync_st = sync_surface_locked(&mut st, surface_id);
            if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
                return sync_st;
            }
            let Some((f, owner_ctx)) = st
                .surfaces
                .get(&surface_id)
                .and_then(|s| Some((s.frame?, s.owner_ctx?)))
            else {
                return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
            };
            let Some(dec) = st.contexts.get(&owner_ctx).and_then(|c| c.dec.as_ref()) else {
                return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
            };
            let Ok(fd) = dec.export_capture_dmabuf(f.cap_index) else {
                return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
            };
            (fd, f)
        }
    };

    let is_p010 = f.fourcc == sys::ASL_V4L2_PIX_FMT_P010;
    // SAFETY: `descriptor` is non-null and points to a `VADRMPRIMESurfaceDescriptor` per `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`.
    let desc = unsafe { &mut *descriptor.cast::<sys::VADRMPRIMESurfaceDescriptor>() };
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
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
