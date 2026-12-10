//! Picture submission, V4L2 sync (`vaSyncSurface` / `vaSyncSurface2`), and DRM PRIME 2 export.

pub(crate) use crate::bitstream::read_pod;
use crate::{
    bitstream::append_annexb_slice,
    config::profile_to_v4l2_fourcc,
    driver::{Driver, DriverState, SurfState, get_driver, lock_decoder},
    h264, hevc, sys,
    v4l2::{DequeueResult, V4l2Decoder, V4l2Frame},
};
use rustix::{
    fd::{IntoRawFd, OwnedFd},
    fs::{MemfdFlags, ftruncate, memfd_create},
};
use std::{
    ffi::{c_int, c_void},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(3);
const VA_TIMEOUT_INFINITE: u64 = u64::MAX;
const POLL_SLICE: Duration = Duration::from_millis(20);
const DRAIN_IDLE_THRESHOLD: Duration = Duration::from_millis(400);

pub(crate) fn probe_first_slice(
    st: &DriverState,
    first_slice_id: sys::VABufferID,
    span: Option<(u32, u32)>,
) -> Result<&[u8], sys::VAStatus> {
    let first_buf = st
        .buffers
        .get(&first_slice_id)
        .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    let first_len = (first_buf.elem_size as usize).saturating_mul(first_buf.num_elements as usize);
    let first_slice = first_buf.data.get(..first_len).unwrap_or(&[]);
    if first_slice.is_empty() {
        return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    }
    if let Some((offset, size)) = span
        && (offset as usize) < first_slice.len()
    {
        let start = offset as usize;
        let end = if size > 0 {
            start.saturating_add(size as usize).min(first_slice.len())
        } else {
            first_slice.len()
        };
        Ok(&first_slice[start..end])
    } else {
        Ok(first_slice)
    }
}

pub(crate) fn append_coded_slices<S: Copy>(
    st: &DriverState,
    pic_bufs: &[sys::VABufferID],
    staging: &mut Vec<u8>,
    slice_span: fn(&S) -> (u32, u32),
) {
    let mut pending_sp_id: Option<sys::VABufferID> = None;
    for &bid in pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        if b.buf_type == sys::VASliceParameterBufferType {
            pending_sp_id = Some(bid);
        } else if b.buf_type == sys::VASliceDataBufferType {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            let slice_data = b.data.get(..total).unwrap_or(&[]);
            if let Some(sp_buf) = pending_sp_id.take().and_then(|id| st.buffers.get(&id))
                && (sp_buf.elem_size as usize) >= std::mem::size_of::<S>()
            {
                let stride = sp_buf.elem_size as usize;
                for j in 0..(sp_buf.num_elements as usize) {
                    if let Some(sp) = j
                        .checked_mul(stride)
                        .and_then(|off| sp_buf.data.get(off..))
                        .and_then(read_pod::<S>)
                    {
                        let (off, sz) = slice_span(&sp);
                        let (off, sz) = (off as usize, sz as usize);
                        if sz > 0
                            && let Some(end) = off.checked_add(sz)
                            && end <= slice_data.len()
                        {
                            append_annexb_slice(staging, &slice_data[off..end]);
                        }
                    }
                }
            } else if !slice_data.is_empty() {
                append_annexb_slice(staging, slice_data);
            }
        }
    }
}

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
        let _ = lock_decoder(dec).requeue_capture(f.cap_index);
    }
    false
}

fn poll_ready_captures(d: &Driver, ctx_id: sys::VAContextID, mut timeout: Duration) {
    loop {
        let Some(dec) = d
            .lock_state()
            .contexts
            .get(&ctx_id)
            .and_then(|c| c.dec.as_ref().map(Arc::clone))
        else {
            break;
        };
        let res = lock_decoder(&dec).dequeue_frame(timeout);
        match res {
            DequeueResult::Frame(f) => {
                let mut st = d.lock_state();
                bind_dequeued_frame(&mut st, ctx_id, f);
                timeout = Duration::ZERO;
            }
            _ => break,
        }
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

pub(crate) unsafe extern "C" fn va_begin_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.lock_state();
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

pub(crate) unsafe extern "C" fn va_render_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
    buffers: *mut sys::VABufferID,
    num_buffers: c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.lock_state();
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

pub(crate) unsafe extern "C" fn va_end_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.lock_state();
    let (target_id, out_fcc, dec) = {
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
            c.dec = Some(Arc::new(Mutex::new(dec)));
        }
        let Some(dec) = c.dec.as_ref().map(Arc::clone) else {
            return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
        };
        (target, out_fcc, dec)
    };
    if !st.surfaces.contains_key(&target_id) {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    }

    let pack_res = if out_fcc == sys::ASL_V4L2_PIX_FMT_H264 {
        h264::pack_frame(&mut st, context)
    } else if out_fcc == sys::ASL_V4L2_PIX_FMT_HEVC {
        hevc::pack_frame(&mut st, context)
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

    let (pts, data) = {
        let Some(c) = st.contexts.get_mut(&context) else {
            return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
        };
        c.submit_gen = c.submit_gen.wrapping_add(1);
        let pts = (i64::from(c.submit_gen) << 24) | i64::from(target_id & 0xff_ffff);
        (pts, std::mem::take(&mut c.staging))
    };
    if let Some(s) = st.surfaces.get_mut(&target_id) {
        s.pending_pts = pts;
        s.state = SurfState::Decoding;
    }
    drop(st);

    let submit_ok = lock_decoder(&dec)
        .submit_frame(&data, pts, keyframe)
        .is_ok();
    {
        let mut st = d.lock_state();
        if let Some(c) = st.contexts.get_mut(&context)
            && c.staging.is_empty()
        {
            c.staging = data;
        }
        if !submit_ok
            && let Some(s) = st.surfaces.get_mut(&target_id)
            && s.pending_pts == pts
        {
            s.state = SurfState::Idle;
        }
    }
    if !submit_ok {
        return sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus;
    }

    poll_ready_captures(d, context, Duration::ZERO);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) fn sync_surface(
    d: &Driver,
    surface_id: sys::VASurfaceID,
    timeout: Option<Duration>,
) -> sys::VAStatus {
    let ctx_id = {
        let st = d.lock_state();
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

    if timeout == Some(Duration::ZERO) {
        poll_ready_captures(d, ctx_id, Duration::ZERO);
        return match d.lock_state().surfaces.get(&surface_id).map(|s| s.state) {
            Some(SurfState::Ready | SurfState::Idle) => sys::VA_STATUS_SUCCESS as sys::VAStatus,
            Some(SurfState::Decoding) => sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus,
            None => sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus,
        };
    }

    let start = Instant::now();
    let mut idle_since = start;
    let mut drained = false;
    loop {
        let dec = {
            let st = d.lock_state();
            if !st
                .surfaces
                .get(&surface_id)
                .is_some_and(|s| s.state == SurfState::Decoding)
            {
                break;
            }
            match st.contexts.get(&ctx_id).and_then(|c| c.dec.as_ref()) {
                Some(dec) => Arc::clone(dec),
                None => break,
            }
        };
        let poll_wait = match timeout {
            Some(budget) => {
                let elapsed = start.elapsed();
                if elapsed >= budget {
                    return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus;
                }
                (budget - elapsed).min(POLL_SLICE)
            }
            None => POLL_SLICE,
        };
        let res = lock_decoder(&dec).dequeue_frame(poll_wait);
        match res {
            DequeueResult::Frame(f) => {
                let mut st = d.lock_state();
                bind_dequeued_frame(&mut st, ctx_id, f);
                idle_since = Instant::now();
            }
            DequeueResult::EosOrError => break,
            DequeueResult::WouldBlock => {
                if !drained && idle_since.elapsed() >= DRAIN_IDLE_THRESHOLD {
                    let _ = lock_decoder(&dec).drain();
                    drained = true;
                }
                if let Some(budget) = timeout
                    && start.elapsed() >= budget
                {
                    return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus;
                }
                std::thread::yield_now();
            }
        }
    }

    if d.lock_state()
        .surfaces
        .get(&surface_id)
        .is_some_and(|s| s.state == SurfState::Ready)
    {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus
    }
}

pub(crate) unsafe extern "C" fn va_sync_surface(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    sync_surface(d, target, Some(DEFAULT_SYNC_TIMEOUT))
}

pub(crate) unsafe extern "C" fn va_sync_surface2(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
    timeout_ns: u64,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let budget = (timeout_ns != VA_TIMEOUT_INFINITE).then(|| Duration::from_nanos(timeout_ns));
    sync_surface(d, target, budget)
}

pub(crate) unsafe extern "C" fn va_query_surface_status(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
    status: *mut sys::VASurfaceStatus,
) -> sys::VAStatus {
    if status.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let Some((state, owner_ctx)) = d
        .lock_state()
        .surfaces
        .get(&target)
        .map(|s| (s.state, s.owner_ctx))
    else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };
    if state == SurfState::Decoding
        && let Some(cid) = owner_ctx
    {
        poll_ready_captures(d, cid, Duration::ZERO);
    }
    let decoding = d
        .lock_state()
        .surfaces
        .get(&target)
        .is_some_and(|s| s.state == SurfState::Decoding);
    // SAFETY: `status` was checked non-null.
    unsafe {
        *status = if decoding {
            sys::VASurfaceRendering
        } else {
            sys::VASurfaceReady
        };
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

fn export_surface_dmabuf(
    d: &Driver,
    surface_id: sys::VASurfaceID,
) -> Result<(OwnedFd, V4l2Frame), sys::VAStatus> {
    let probe = {
        let st = d.lock_state();
        let Some(s) = st.surfaces.get(&surface_id) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        if s.state == SurfState::Idle && s.frame.is_none() {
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
    let (f, dec) = {
        let st = d.lock_state();
        let Some((f, owner_ctx)) = st
            .surfaces
            .get(&surface_id)
            .and_then(|s| Some((s.frame?, s.owner_ctx?)))
        else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        let Some(dec) = st.contexts.get(&owner_ctx).and_then(|c| c.dec.as_ref()) else {
            return Err(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus);
        };
        (f, Arc::clone(dec))
    };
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
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let (dmabuf_fd, f) = match export_surface_dmabuf(d, surface_id) {
        Ok(pair) => pair,
        Err(status) => return status,
    };
    // SAFETY: `descriptor` is non-null and points to a `VADRMPRIMESurfaceDescriptor` per `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`.
    let desc = unsafe { &mut *descriptor.cast::<sys::VADRMPRIMESurfaceDescriptor>() };
    fill_drm_prime_descriptor(desc, dmabuf_fd, &f, flags);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
