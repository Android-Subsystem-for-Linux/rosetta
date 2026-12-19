//! Picture submission (decode & encode dispatch) and V4L2 sync (`vaSyncSurface` / `vaSyncSurface2`).

mod export;
pub(crate) use export::va_export_surface_handle;

pub(crate) use crate::bitstream::read_pod;
use crate::{
    bitstream::append_annexb_slice,
    config::{is_encode_entrypoint, profile_to_v4l2_fourcc},
    driver::{Buffer, Context, Driver, DriverState, EncodePin, SurfState, get_driver},
    encode, h264, hevc, sys,
    v4l2::{DequeueResult, V4l2DecoderHandle, V4l2Frame},
};
use std::{
    collections::HashMap,
    ffi::c_int,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(3);
const VA_TIMEOUT_INFINITE: u64 = u64::MAX;
const POLL_SLICE: Duration = Duration::from_millis(20);
const DRAIN_IDLE_THRESHOLD: Duration = Duration::from_millis(400);

pub(crate) fn probe_first_slice(
    buffers: &HashMap<sys::VABufferID, Buffer>,
    first_slice_id: sys::VABufferID,
    span: Option<(u32, u32)>,
) -> Result<&[u8], sys::VAStatus> {
    let first_buf = buffers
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
    buffers: &HashMap<sys::VABufferID, Buffer>,
    pic_bufs: &[sys::VABufferID],
    staging: &mut Vec<u8>,
    slice_span: fn(&S) -> (u32, u32),
) {
    let mut pending_sp_id: Option<sys::VABufferID> = None;
    for &bid in pic_bufs {
        let Some(b) = buffers.get(&bid) else {
            continue;
        };
        if b.buf_type == sys::VASliceParameterBufferType {
            pending_sp_id = Some(bid);
        } else if b.buf_type == sys::VASliceDataBufferType {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            let slice_data = b.data.get(..total).unwrap_or(&[]);
            if let Some(sp_buf) = pending_sp_id.take().and_then(|id| buffers.get(&id))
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
            matches!(
                s.state,
                SurfState::Decoding { owner_ctx, pts } if owner_ctx == ctx_id && pts == f.pts_us
            )
        })
        .map(|(&id, _)| id);

    if let Some(sid) = matched_id {
        st.release_surface_capture(sid);
        if let Some(s) = st.surfaces.get_mut(&sid) {
            s.state = SurfState::Ready {
                owner_ctx: ctx_id,
                frame: f,
            };
            return true;
        }
    }
    if let Some(dec) = st.contexts.get(&ctx_id).and_then(|c| c.dec.as_ref()) {
        let _ = dec.requeue_capture(f.cap_index);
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
        let res = dec.lock().dequeue_frame(timeout);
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
    c: &mut Context,
    buffers: &HashMap<sys::VABufferID, Buffer>,
) -> Result<bool, sys::VAStatus> {
    c.staging.clear();
    for &bid in &c.pic_bufs {
        if let Some(b) = buffers.get(&bid)
            && b.buf_type == sys::VASliceDataBufferType
        {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            if let Some(slice) = b.data.get(..total) {
                c.staging.extend_from_slice(slice);
            }
        }
    }
    if !c.staging.is_empty() {
        Ok(false)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

fn begin_encode_picture(
    d: &Driver,
    context: sys::VAContextID,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    let needs_sync = {
        let mut st = d.lock_state();
        if let Some(stale) = st
            .contexts
            .get_mut(&context)
            .and_then(|c| c.cur_encode_pin.take())
        {
            st.unpin_capture(stale.dec_ctx, stale.frame.cap_index);
        }
        let Some(s) = st.surfaces.get(&target) else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        matches!(s.state, SurfState::Decoding { .. })
    };
    if needs_sync {
        let sync_st = sync_surface(d, target, Some(DEFAULT_SYNC_TIMEOUT));
        if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
            return sync_st;
        }
    }

    let mut st = d.lock_state();
    if !st.contexts.contains_key(&context) {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    let Some(s) = st.surfaces.get(&target) else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };
    let encode_pin = match s.state {
        SurfState::Ready { owner_ctx, frame } => Some(EncodePin {
            dec_ctx: owner_ctx,
            frame,
        }),
        _ => None,
    };
    if let Some(pin) = encode_pin {
        st.pin_capture(pin.dec_ctx, pin.frame.cap_index);
    }
    if let Some(c) = st.contexts.get_mut(&context) {
        c.cur_encode_pin = encode_pin;
        c.cur_target = Some(target);
        c.pic_bufs.clear();
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_begin_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
    target: sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let is_encode = {
        let st = d.lock_state();
        let Some(c) = st.contexts.get(&context) else {
            return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
        };
        if !st.surfaces.contains_key(&target) {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        }
        is_encode_entrypoint(c.entrypoint)
    };
    if is_encode {
        return begin_encode_picture(d, context, target);
    }

    let mut st = d.lock_state();
    if !st.contexts.contains_key(&context) {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    if !st.surfaces.contains_key(&target) {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    }
    st.release_surface_capture(target);
    if let Some(s) = st.surfaces.get_mut(&target) {
        s.state = SurfState::Idle {
            owner_ctx: Some(context),
        };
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
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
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

fn ensure_decoder(c: &mut crate::driver::Context, out_fcc: u32) -> Option<Arc<V4l2DecoderHandle>> {
    if c.dec.is_none() {
        let cap_fcc = if c.rt_format == sys::VA_RT_FORMAT_YUV420_10 {
            sys::ASL_V4L2_PIX_FMT_P010
        } else {
            sys::ASL_V4L2_PIX_FMT_NV12
        };
        let dec =
            V4l2DecoderHandle::open(out_fcc, cap_fcc, c.width, c.height, c.num_targets + 8).ok()?;
        c.dec = Some(Arc::new(dec));
    }
    c.dec.as_ref().map(Arc::clone)
}

fn end_decode_picture(d: &Driver, context: sys::VAContextID) -> sys::VAStatus {
    let mut st = d.lock_state();
    let DriverState {
        contexts,
        surfaces,
        buffers,
        ..
    } = &mut *st;
    let Some(c) = contexts.get_mut(&context) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let Some(target_id) = c.cur_target else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };
    let out_fcc = profile_to_v4l2_fourcc(c.profile);
    let Some(dec) = ensure_decoder(c, out_fcc) else {
        return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
    };
    let Some(surface) = surfaces.get_mut(&target_id) else {
        return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
    };

    let pack_res = if out_fcc == sys::ASL_V4L2_PIX_FMT_H264 {
        h264::pack_frame(c, buffers)
    } else if out_fcc == sys::ASL_V4L2_PIX_FMT_HEVC {
        hevc::pack_frame(c, buffers)
    } else {
        pack_passthrough_frame(c, buffers)
    };
    c.pic_bufs.clear();
    let keyframe = match pack_res {
        Ok(k) => k,
        Err(status) => return status,
    };

    c.submit_gen = c.submit_gen.wrapping_add(1);
    let pts = (i64::from(c.submit_gen) << 24) | i64::from(target_id & 0xff_ffff);
    let data = std::mem::take(&mut c.staging);
    surface.state = SurfState::Decoding {
        owner_ctx: context,
        pts,
    };
    drop(st);

    let submit_ok = dec.lock().submit_frame(&data, pts, keyframe).is_ok();
    {
        let mut st = d.lock_state();
        if let Some(c) = st.contexts.get_mut(&context)
            && c.staging.is_empty()
        {
            c.staging = data;
        }
        if !submit_ok
            && let Some(s) = st.surfaces.get_mut(&target_id)
            && matches!(s.state, SurfState::Decoding { pts: p, .. } if p == pts)
        {
            s.state = SurfState::Idle {
                owner_ctx: Some(context),
            };
        }
    }
    if !submit_ok {
        return sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus;
    }

    poll_ready_captures(d, context, Duration::ZERO);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_end_picture(
    ctx: sys::VADriverContextP,
    context: sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let is_encode = {
        let st = d.lock_state();
        let Some(c) = st.contexts.get(&context) else {
            return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
        };
        is_encode_entrypoint(c.entrypoint)
    };
    if is_encode {
        encode::end_encode_picture(d, context)
    } else {
        end_decode_picture(d, context)
    }
}

fn active_decoding_handle(
    d: &Driver,
    surface_id: sys::VASurfaceID,
    ctx_id: sys::VAContextID,
) -> Option<Arc<V4l2DecoderHandle>> {
    let st = d.lock_state();
    if !st
        .surfaces
        .get(&surface_id)
        .is_some_and(|s| matches!(s.state, SurfState::Decoding { .. }))
    {
        return None;
    }
    st.contexts
        .get(&ctx_id)
        .and_then(|c| c.dec.as_ref())
        .map(Arc::clone)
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
        let SurfState::Decoding { owner_ctx: cid, .. } = s.state else {
            return sys::VA_STATUS_SUCCESS as sys::VAStatus;
        };
        if st.contexts.get(&cid).and_then(|c| c.dec.as_ref()).is_none() {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        }
        cid
    };

    if timeout == Some(Duration::ZERO) {
        poll_ready_captures(d, ctx_id, Duration::ZERO);
        return match d.lock_state().surfaces.get(&surface_id).map(|s| &s.state) {
            Some(SurfState::Decoding { .. }) => sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus,
            Some(_) => sys::VA_STATUS_SUCCESS as sys::VAStatus,
            None => sys::VA_STATUS_ERROR_DECODING_ERROR as sys::VAStatus,
        };
    }

    let start = Instant::now();
    let mut idle_since = start;
    let mut drained = false;
    while let Some(dec) = active_decoding_handle(d, surface_id, ctx_id) {
        let poll_wait = match timeout {
            Some(budget) => match budget.checked_sub(start.elapsed()) {
                Some(rem) if !rem.is_zero() => rem.min(POLL_SLICE),
                _ => return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus,
            },
            None => POLL_SLICE,
        };
        match dec.lock().dequeue_frame(poll_wait) {
            DequeueResult::Frame(f) => {
                bind_dequeued_frame(&mut d.lock_state(), ctx_id, f);
                idle_since = Instant::now();
            }
            DequeueResult::EosOrError => break,
            DequeueResult::WouldBlock => {
                if !drained && idle_since.elapsed() >= DRAIN_IDLE_THRESHOLD {
                    let _ = dec.lock().drain();
                    drained = true;
                }
                if timeout.is_some_and(|budget| start.elapsed() >= budget) {
                    return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus;
                }
                std::thread::yield_now();
            }
        }
    }

    if d.lock_state()
        .surfaces
        .get(&surface_id)
        .is_some_and(|s| matches!(s.state, SurfState::Ready { .. }))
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
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    sync_surface(d, target, Some(DEFAULT_SYNC_TIMEOUT))
}

pub(crate) unsafe extern "C" fn va_sync_surface2(
    ctx: sys::VADriverContextP,
    target: sys::VASurfaceID,
    timeout_ns: u64,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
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
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let decoding_ctx = {
        let st = d.lock_state();
        let Some(s) = st.surfaces.get(&target) else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        match s.state {
            SurfState::Decoding { owner_ctx, .. } => Some(owner_ctx),
            _ => None,
        }
    };
    if let Some(cid) = decoding_ctx {
        poll_ready_captures(d, cid, Duration::ZERO);
    }
    let decoding = d
        .lock_state()
        .surfaces
        .get(&target)
        .is_some_and(|s| matches!(s.state, SurfState::Decoding { .. }));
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
