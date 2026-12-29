//! VA-API hardware encode picture pipeline (`VAEntrypointEncSlice` / `VAEntrypointEncSliceLP`)
//! over `/dev/video33`, supporting zero-copy decode->encode transcode, DRM PRIME dma-buf input,
//! and CPU-uploaded `vaPutImage` surfaces.

use crate::{
    bitstream::read_pod,
    caps::{Codec, EncInputFormats},
    config::profile_to_v4l2_fourcc,
    driver::{
        Buffer, CapturePinGuard, CodedBuffer, CpuSurface, Driver, EncodePin, ExternalSurface,
        SurfState,
    },
    encode_params::{EncSessionParams, H264SeqInput, HevcSeqInput, align_even},
    pixel::{
        PlaneRegion, Rgb32Order, convert_rgb32_to_nv12, copy_nv12_region, copy_packed32_region,
    },
    sys,
    v4l2::{V4l2Color, V4l2DecoderHandle, V4l2Frame},
    v4l2_enc::{DmabufInput, EncMemMode, EncOpenConfig, EncodedFrame, V4l2EncoderHandle},
};
use rustix::{fd::AsFd, io::Errno};
use std::{
    collections::HashMap,
    mem::offset_of,
    sync::Arc,
    time::{Duration, Instant},
};

struct EncFrameSpec {
    coded_buf: sys::VABufferID,
    force_keyframe: bool,
}

enum EncodeSource {
    Decoded {
        dec: Arc<V4l2DecoderHandle>,
        frame: V4l2Frame,
    },
    External(Arc<ExternalSurface>),
    Cpu(Arc<CpuSurface>),
    Blank {
        width: u32,
        height: u32,
    },
}

struct PreparedEncode {
    profile: sys::VAProfile,
    target_id: sys::VASurfaceID,
    params: EncSessionParams,
    pts_us: i64,
    spec: EncFrameSpec,
    existing_enc: Option<Arc<V4l2EncoderHandle>>,
    source: EncodeSource,
    pin: Option<EncodePin>,
}

fn parse_h264_seq(data: &[u8], params: &mut EncSessionParams) {
    let Some(seq) = read_pod::<sys::VAEncSequenceParameterBufferH264>(data) else {
        return;
    };
    // SAFETY: `seq_fields.bits` and `vui_fields.bits` are standard libva bitfield views.
    let (sf, vf) = unsafe { (seq.seq_fields.bits, seq.vui_fields.bits) };
    params.apply_h264_sequence(&H264SeqInput {
        picture_width_in_mbs: seq.picture_width_in_mbs,
        picture_height_in_mbs: seq.picture_height_in_mbs,
        frame_mbs_only_flag: sf.frame_mbs_only_flag() != 0,
        frame_cropping_flag: seq.frame_cropping_flag != 0,
        crop_left: seq.frame_crop_left_offset,
        crop_right: seq.frame_crop_right_offset,
        crop_top: seq.frame_crop_top_offset,
        crop_bottom: seq.frame_crop_bottom_offset,
        intra_period: seq.intra_period,
        intra_idr_period: seq.intra_idr_period,
        bits_per_second: seq.bits_per_second,
        level_idc: seq.level_idc,
        timing_info_present: seq.vui_parameters_present_flag != 0
            && vf.timing_info_present_flag() != 0,
        num_units_in_tick: seq.num_units_in_tick,
        time_scale: seq.time_scale,
    });
}

fn parse_hevc_seq(data: &[u8], params: &mut EncSessionParams) {
    let Some(seq) = read_pod::<sys::VAEncSequenceParameterBufferHEVC>(data) else {
        return;
    };
    // SAFETY: `vui_fields.bits` is a standard libva bitfield view.
    let vf = unsafe { seq.vui_fields.bits };
    params.apply_hevc_sequence(&HevcSeqInput {
        width: seq.pic_width_in_luma_samples,
        height: seq.pic_height_in_luma_samples,
        intra_period: seq.intra_period,
        intra_idr_period: seq.intra_idr_period,
        bits_per_second: seq.bits_per_second,
        general_level_idc: seq.general_level_idc,
        timing_info_present: seq.vui_parameters_present_flag != 0
            && vf.vui_timing_info_present_flag() != 0,
        num_units_in_tick: seq.vui_num_units_in_tick,
        time_scale: seq.vui_time_scale,
    });
}

fn parse_misc_param(data: &[u8], params: &mut EncSessionParams) {
    let Some(misc_type) = read_pod::<sys::VAEncMiscParameterType>(data) else {
        return;
    };
    let payload_off = offset_of!(sys::VAEncMiscParameterBuffer, data);
    let Some(payload) = data.get(payload_off..) else {
        return;
    };
    if misc_type == sys::VAEncMiscParameterTypeRateControl
        && let Some(rc) = read_pod::<sys::VAEncMiscParameterRateControl>(payload)
    {
        params.apply_rate_control(rc.bits_per_second, rc.target_percentage);
    } else if misc_type == sys::VAEncMiscParameterTypeFrameRate
        && let Some(fr) = read_pod::<sys::VAEncMiscParameterFrameRate>(payload)
    {
        params.apply_va_framerate(fr.framerate);
    }
}

fn parse_pic_param(
    codec: Codec,
    data: &[u8],
    coded_buf: &mut Option<sys::VABufferID>,
    force_keyframe: &mut bool,
) {
    match codec {
        Codec::H264 => {
            if let Some(pic) = read_pod::<sys::VAEncPictureParameterBufferH264>(data) {
                *coded_buf = Some(pic.coded_buf);
                // SAFETY: `pic_fields.bits` is a standard libva bitfield view.
                let pf = unsafe { pic.pic_fields.bits };
                if pf.idr_pic_flag() != 0 {
                    *force_keyframe = true;
                }
            }
        }
        Codec::Hevc => {
            if let Some(pic) = read_pod::<sys::VAEncPictureParameterBufferHEVC>(data) {
                *coded_buf = Some(pic.coded_buf);
                // SAFETY: `pic_fields.bits` is a standard libva bitfield view.
                let pf = unsafe { pic.pic_fields.bits };
                if pf.idr_pic_flag() != 0 || pf.coding_type() == 1 {
                    *force_keyframe = true;
                }
            }
        }
        Codec::Vp8 | Codec::Vp9 | Codec::Av1 => {}
    }
}

fn parse_slice_param(codec: Codec, data: &[u8], force_keyframe: &mut bool) {
    match codec {
        Codec::H264 => {
            if let Some(sl) = read_pod::<sys::VAEncSliceParameterBufferH264>(data)
                && sl.slice_type % 5 == 2
            {
                *force_keyframe = true;
            }
        }
        Codec::Hevc => {
            if let Some(sl) = read_pod::<sys::VAEncSliceParameterBufferHEVC>(data)
                && sl.slice_type == 2
            {
                *force_keyframe = true;
            }
        }
        Codec::Vp8 | Codec::Vp9 | Codec::Av1 => {}
    }
}

fn parse_encode_buffers(
    codec: Codec,
    params: &mut EncSessionParams,
    buffers: &HashMap<sys::VABufferID, Buffer>,
    pic_bufs: &[sys::VABufferID],
) -> Result<EncFrameSpec, sys::VAStatus> {
    let mut coded_buf = None;
    let mut force_keyframe = false;

    for &bid in pic_bufs {
        let Some(b) = buffers.get(&bid) else {
            continue;
        };
        match b.buf_type {
            sys::VAEncSequenceParameterBufferType => match codec {
                Codec::H264 => parse_h264_seq(&b.data, params),
                Codec::Hevc => parse_hevc_seq(&b.data, params),
                Codec::Vp8 | Codec::Vp9 | Codec::Av1 => {}
            },
            sys::VAEncPictureParameterBufferType => {
                parse_pic_param(codec, &b.data, &mut coded_buf, &mut force_keyframe);
            }
            sys::VAEncSliceParameterBufferType => {
                parse_slice_param(codec, &b.data, &mut force_keyframe);
            }
            sys::VAEncMiscParameterBufferType => parse_misc_param(&b.data, params),
            _ => {}
        }
    }

    let coded_id = coded_buf
        .filter(|&id| id != sys::VA_INVALID_ID)
        .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
    if !buffers
        .get(&coded_id)
        .is_some_and(|b| b.buf_type == sys::VAEncCodedBufferType)
    {
        return Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus);
    }
    Ok(EncFrameSpec {
        coded_buf: coded_id,
        force_keyframe,
    })
}

fn encoder_supports_v4l2_input(inputs: EncInputFormats, v4l2_fourcc: u32) -> bool {
    match v4l2_fourcc {
        f if f == sys::ASL_V4L2_PIX_FMT_NV12 => inputs.nv12,
        f if f == sys::ASL_V4L2_PIX_FMT_ABGR32 => inputs.abgr32,
        f if f == sys::ASL_V4L2_PIX_FMT_XBGR32 => inputs.xbgr32,
        f if f == sys::ASL_V4L2_PIX_FMT_ARGB32 => inputs.argb32,
        f if f == sys::ASL_V4L2_PIX_FMT_XRGB32 => inputs.xrgb32,
        f if f == sys::ASL_V4L2_PIX_FMT_RGBA32 => inputs.rgba32,
        f if f == sys::ASL_V4L2_PIX_FMT_RGBX32 => inputs.rgbx32,
        _ => false,
    }
}

fn va_rgb_order(va_fourcc: u32) -> Rgb32Order {
    match va_fourcc {
        f if f == sys::VA_FOURCC_RGBA || f == sys::VA_FOURCC_RGBX => Rgb32Order::Rgba,
        f if f == sys::VA_FOURCC_ARGB || f == sys::VA_FOURCC_XRGB => Rgb32Order::Argb,
        _ => Rgb32Order::Bgra,
    }
}

fn ensure_encoder(
    existing: Option<Arc<V4l2EncoderHandle>>,
    open_cfg: &EncOpenConfig,
) -> Result<Arc<V4l2EncoderHandle>, Errno> {
    if let Some(handle) = existing
        && handle.lock().matches(
            open_cfg.in_fourcc,
            open_cfg.width,
            open_cfg.height,
            open_cfg.stride,
            open_cfg.mem_mode,
            open_cfg.color,
        )
    {
        return Ok(handle);
    }
    Ok(Arc::new(V4l2EncoderHandle::open(open_cfg)?))
}

fn nv12_size(stride: u32, height: u32) -> u32 {
    stride
        .saturating_mul(height)
        .saturating_add(stride.saturating_mul(height.div_ceil(2)))
}

fn encode_decoded_source(
    prep: &PreparedEncode,
    dec: &V4l2DecoderHandle,
    frame: V4l2Frame,
) -> Result<(Arc<V4l2EncoderHandle>, Vec<EncodedFrame>), sys::VAStatus> {
    let dmabuf_fd = dec
        .export_capture_dmabuf(frame.cap_index)
        .map_err(|_| sys::VA_STATUS_ERROR_ENCODING_ERROR as sys::VAStatus)?;
    let vis_w = if frame.crop_w > 0 {
        frame.crop_w
    } else {
        frame.width
    };
    let vis_h = if frame.crop_h > 0 {
        frame.crop_h
    } else {
        frame.height
    };
    let enc_w = if prep.params.width > 0 {
        prep.params.width
    } else {
        vis_w
    };
    let enc_h = if prep.params.height > 0 {
        prep.params.height
    } else {
        vis_h
    };
    let stride = frame.stride_y.max(frame.width);
    let sizeimage = frame.sizeimage.max(nv12_size(stride, frame.height));
    encode_dmabuf_surface(
        prep,
        frame.fourcc,
        (enc_w, enc_h, stride, sizeimage),
        frame.color,
        &DmabufInput {
            fd: dmabuf_fd.as_fd(),
            bytesused: sizeimage,
            length: sizeimage,
            data_offset: 0,
        },
    )
}

fn encode_external_source(
    d: &Driver,
    prep: &PreparedEncode,
    ext: &ExternalSurface,
) -> Result<(Arc<V4l2EncoderHandle>, Vec<EncodedFrame>), sys::VAStatus> {
    if !encoder_supports_v4l2_input(d.caps.enc.inputs, ext.v4l2_fourcc) {
        return Err(sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus);
    }
    encode_dmabuf_surface(
        prep,
        ext.v4l2_fourcc,
        (ext.width, ext.height, ext.stride_y, ext.size),
        V4l2Color::default(),
        &DmabufInput {
            fd: ext.fd.as_fd(),
            bytesused: ext.size,
            length: ext.size,
            data_offset: ext.offset_y,
        },
    )
}

fn encode_dmabuf_surface(
    prep: &PreparedEncode,
    in_fourcc: u32,
    geom: (u32, u32, u32, u32),
    color: V4l2Color,
    input: &DmabufInput<'_>,
) -> Result<(Arc<V4l2EncoderHandle>, Vec<EncodedFrame>), sys::VAStatus> {
    let (width, height, stride, sizeimage) = geom;
    let open_cfg = EncOpenConfig {
        profile: prep.profile,
        out_fourcc: profile_to_v4l2_fourcc(prep.profile),
        in_fourcc,
        width,
        height,
        stride,
        sizeimage,
        mem_mode: EncMemMode::Dmabuf,
        params: prep.params,
        color,
    };
    let enc = ensure_encoder(prep.existing_enc.clone(), &open_cfg)
        .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
    let ready = enc
        .lock()
        .encode_dmabuf(input, prep.pts_us, &prep.params, prep.spec.force_keyframe)
        .map_err(|_| sys::VA_STATUS_ERROR_ENCODING_ERROR as sys::VAStatus)?;
    Ok((enc, ready))
}

fn fill_cpu_mmap_buffer(
    cpu: &CpuSurface,
    in_fourcc: u32,
    fallback_stride: u32,
    dst: &mut [u8],
    neg_stride: u32,
    neg_h: u32,
) -> Result<u32, Errno> {
    let h = neg_h.max(cpu.height) as usize;
    let s = neg_stride.max(fallback_stride) as usize;
    let region = PlaneRegion {
        src_x: 0,
        src_y: 0,
        dst_x: 0,
        dst_y: 0,
        width: cpu.width as usize,
        height: cpu.height as usize,
    };
    if in_fourcc == sys::ASL_V4L2_PIX_FMT_NV12 {
        let uv_off = s * h;
        let need = uv_off + s * h.div_ceil(2);
        if need > dst.len() {
            return Err(Errno::MSGSIZE);
        }
        if cpu.va_fourcc == sys::VA_FOURCC_NV12 {
            copy_nv12_region(
                &cpu.data,
                cpu.stride_y as usize,
                cpu.uv_offset as usize,
                dst,
                s,
                uv_off,
                region,
            );
        } else {
            convert_rgb32_to_nv12(
                &cpu.data,
                cpu.stride_y as usize,
                cpu.width as usize,
                cpu.height as usize,
                va_rgb_order(cpu.va_fourcc),
                dst,
                s,
                uv_off,
                s,
            );
        }
        return Ok(need as u32);
    }
    let need = s * h;
    if need > dst.len() {
        return Err(Errno::MSGSIZE);
    }
    copy_packed32_region(&cpu.data, cpu.stride_y as usize, dst, s, region);
    Ok(need as u32)
}

fn encode_cpu_source(
    d: &Driver,
    prep: &PreparedEncode,
    cpu: &CpuSurface,
) -> Result<(Arc<V4l2EncoderHandle>, Vec<EncodedFrame>), sys::VAStatus> {
    let direct = cpu.v4l2_fourcc == sys::ASL_V4L2_PIX_FMT_NV12
        || encoder_supports_v4l2_input(d.caps.enc.inputs, cpu.v4l2_fourcc);
    let (in_fourcc, stride, sizeimage) = if direct {
        (cpu.v4l2_fourcc, cpu.stride_y, cpu.data.len() as u32)
    } else {
        (
            sys::ASL_V4L2_PIX_FMT_NV12,
            cpu.width,
            nv12_size(cpu.width, cpu.height),
        )
    };
    let open_cfg = EncOpenConfig {
        profile: prep.profile,
        out_fourcc: profile_to_v4l2_fourcc(prep.profile),
        in_fourcc,
        width: cpu.width,
        height: cpu.height,
        stride,
        sizeimage,
        mem_mode: EncMemMode::Mmap,
        params: prep.params,
        color: V4l2Color::default(),
    };
    let enc = ensure_encoder(prep.existing_enc.clone(), &open_cfg)
        .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
    let ready = enc
        .lock()
        .encode_mmap(
            prep.pts_us,
            &prep.params,
            prep.spec.force_keyframe,
            |dst, neg_stride, neg_h| {
                fill_cpu_mmap_buffer(cpu, in_fourcc, stride, dst, neg_stride, neg_h)
            },
        )
        .map_err(|_| sys::VA_STATUS_ERROR_ENCODING_ERROR as sys::VAStatus)?;
    Ok((enc, ready))
}

fn encode_blank_source(
    prep: &PreparedEncode,
    width: u32,
    height: u32,
) -> Result<(Arc<V4l2EncoderHandle>, Vec<EncodedFrame>), sys::VAStatus> {
    let (w, h) = (align_even(width.max(16)), align_even(height.max(16)));
    let sizeimage = nv12_size(w, h);
    let open_cfg = EncOpenConfig {
        profile: prep.profile,
        out_fourcc: profile_to_v4l2_fourcc(prep.profile),
        in_fourcc: sys::ASL_V4L2_PIX_FMT_NV12,
        width: w,
        height: h,
        stride: w,
        sizeimage,
        mem_mode: EncMemMode::Mmap,
        params: prep.params,
        color: V4l2Color::default(),
    };
    let enc = ensure_encoder(prep.existing_enc.clone(), &open_cfg)
        .map_err(|_| sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus)?;
    let ready = enc
        .lock()
        .encode_mmap(
            prep.pts_us,
            &prep.params,
            prep.spec.force_keyframe,
            |dst, neg_stride, neg_h| {
                let s = neg_stride.max(w) as usize;
                let hh = neg_h.max(h) as usize;
                let uv_off = s * hh;
                let need = uv_off + s * hh.div_ceil(2);
                if need > dst.len() {
                    return Err(Errno::MSGSIZE);
                }
                dst[..uv_off].fill(16);
                dst[uv_off..need].fill(128);
                Ok(need as u32)
            },
        )
        .map_err(|_| sys::VA_STATUS_ERROR_ENCODING_ERROR as sys::VAStatus)?;
    Ok((enc, ready))
}

fn resolve_encode_source(
    contexts: &HashMap<sys::VAContextID, crate::driver::Context>,
    surfaces: &HashMap<sys::VASurfaceID, crate::driver::Surface>,
    pin: Option<EncodePin>,
    target_id: sys::VASurfaceID,
    params: &EncSessionParams,
) -> Result<EncodeSource, sys::VAStatus> {
    if let Some(p) = pin {
        let Some(dec) = contexts
            .get(&p.dec_ctx)
            .and_then(|dc| dc.dec.as_ref().map(Arc::clone))
        else {
            return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
        };
        return Ok(EncodeSource::Decoded {
            dec,
            frame: p.frame,
        });
    }
    let Some(surf) = surfaces.get(&target_id) else {
        return Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus);
    };
    match &surf.state {
        SurfState::External(ext) => Ok(EncodeSource::External(Arc::clone(ext))),
        SurfState::CpuUploaded(cpu) => Ok(EncodeSource::Cpu(Arc::clone(cpu))),
        SurfState::Idle { .. } => Ok(EncodeSource::Blank {
            width: params.width,
            height: params.height,
        }),
        SurfState::Decoding { .. } | SurfState::Ready { .. } => {
            Err(sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus)
        }
    }
}

fn prepare_encode(d: &Driver, context: sys::VAContextID) -> Result<PreparedEncode, sys::VAStatus> {
    let mut st = d.lock_state();
    let pin = st
        .contexts
        .get_mut(&context)
        .and_then(|c| c.cur_encode_pin.take());
    let unpin_err =
        |st: &mut crate::driver::DriverState, pin: Option<EncodePin>, status: sys::VAStatus| {
            if let Some(p) = pin {
                st.unpin_capture(p.dec_ctx, p.frame.cap_index);
            }
            Err(status)
        };

    let crate::driver::DriverState {
        contexts,
        surfaces,
        buffers,
        ..
    } = &mut *st;
    let Some(c) = contexts.get_mut(&context) else {
        return unpin_err(&mut st, pin, sys::VA_STATUS_ERROR_INVALID_CONTEXT as _);
    };
    let Some(target_id) = c.cur_target else {
        return unpin_err(&mut st, pin, sys::VA_STATUS_ERROR_INVALID_SURFACE as _);
    };
    let pic_bufs = std::mem::take(&mut c.pic_bufs);
    let spec = match parse_encode_buffers(c.enc_params.codec, &mut c.enc_params, buffers, &pic_bufs)
    {
        Ok(s) => s,
        Err(status) => return unpin_err(&mut st, pin, status),
    };
    let frame_idx = c.submit_gen;
    c.submit_gen = c.submit_gen.wrapping_add(1);
    let params = c.enc_params;
    let pts_us = i64::from(frame_idx)
        .saturating_mul(1_000_000)
        .saturating_mul(i64::from(params.fps_den.max(1)))
        / i64::from(params.fps_num.max(1));
    let profile = c.profile;
    let existing_enc = c.enc.as_ref().map(Arc::clone);
    let source = match resolve_encode_source(contexts, surfaces, pin, target_id, &params) {
        Ok(s) => s,
        Err(status) => return unpin_err(&mut st, pin, status),
    };
    Ok(PreparedEncode {
        profile,
        target_id,
        params,
        pts_us,
        spec,
        existing_enc,
        source,
        pin,
    })
}

fn bind_encoded_frame(
    st: &mut crate::driver::DriverState,
    ctx_id: sys::VAContextID,
    encoded: EncodedFrame,
) {
    let Some((coded_buf_id, _surf_id, codec)) = st
        .contexts
        .get_mut(&ctx_id)
        .and_then(|c| c.pending_coded_bufs.pop_front())
    else {
        return;
    };
    if let Some(coded_buf) = st.buffers.get_mut(&coded_buf_id) {
        coded_buf
            .coded
            .get_or_insert_with(CodedBuffer::new)
            .set_encoded(codec, encoded.data);
    }
}

pub(crate) fn end_encode_picture(d: &Driver, context: sys::VAContextID) -> sys::VAStatus {
    let prep = match prepare_encode(d, context) {
        Ok(p) => p,
        Err(status) => return status,
    };
    // Guard created outside `Driver::state` lock; drops only after `/dev/video33` `DQBUF(OUTPUT)`.
    let _pin_guard = prep
        .pin
        .map(|p| CapturePinGuard::new(d, p.dec_ctx, p.frame.cap_index));

    let res = match &prep.source {
        EncodeSource::Decoded { dec, frame } => encode_decoded_source(&prep, dec, *frame),
        EncodeSource::External(ext) => encode_external_source(d, &prep, ext),
        EncodeSource::Cpu(cpu) => encode_cpu_source(d, &prep, cpu),
        EncodeSource::Blank { width, height } => encode_blank_source(&prep, *width, *height),
    };
    drop(_pin_guard);

    let Ok((enc, ready_frames)) = res else {
        return res
            .err()
            .unwrap_or(sys::VA_STATUS_ERROR_OPERATION_FAILED as _);
    };

    let mut st = d.lock_state();
    if !st.buffers.contains_key(&prep.spec.coded_buf) {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    }
    if let Some(c) = st.contexts.get_mut(&context) {
        c.enc = Some(enc);
        c.pending_coded_bufs
            .push_back((prep.spec.coded_buf, prep.target_id, prep.params.codec));
    }
    for encoded in ready_frames {
        bind_encoded_frame(&mut st, context, encoded);
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

fn find_pending_encode_ctx(
    d: &Driver,
    target_buf: Option<sys::VABufferID>,
    target_surf: Option<sys::VASurfaceID>,
) -> Option<(sys::VAContextID, Arc<V4l2EncoderHandle>)> {
    let st = d.lock_state();
    for (&ctx_id, c) in &st.contexts {
        let matches = c.pending_coded_bufs.iter().any(|&(bid, sid, _)| {
            target_buf.is_some_and(|b| b == bid) || target_surf.is_some_and(|s| s == sid)
        });
        if matches && let Some(enc) = c.enc.as_ref() {
            return Some((ctx_id, Arc::clone(enc)));
        }
    }
    None
}

fn sync_pending_encode(
    d: &Driver,
    target_buf: Option<sys::VABufferID>,
    target_surf: Option<sys::VASurfaceID>,
    timeout: Option<Duration>,
) -> sys::VAStatus {
    let start = Instant::now();
    while let Some((ctx_id, enc)) = find_pending_encode_ctx(d, target_buf, target_surf) {
        let poll_wait = match timeout {
            Some(Duration::ZERO) => Some(Duration::ZERO),
            Some(budget) => match budget.checked_sub(start.elapsed()) {
                Some(rem) if !rem.is_zero() => Some(rem.min(Duration::from_millis(50))),
                _ => return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus,
            },
            None => Some(Duration::from_millis(50)),
        };
        match enc.lock().poll_encoded_frame(poll_wait) {
            Ok(Some(encoded)) => {
                let mut st = d.lock_state();
                bind_encoded_frame(&mut st, ctx_id, encoded);
            }
            Ok(None) => {
                if timeout == Some(Duration::ZERO)
                    || timeout.is_some_and(|budget| start.elapsed() >= budget)
                {
                    return sys::VA_STATUS_ERROR_TIMEDOUT as sys::VAStatus;
                }
            }
            Err(_) => return sys::VA_STATUS_ERROR_ENCODING_ERROR as sys::VAStatus,
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) fn sync_coded_buffer(
    d: &Driver,
    buf_id: sys::VABufferID,
    timeout: Option<Duration>,
) -> sys::VAStatus {
    sync_pending_encode(d, Some(buf_id), None, timeout)
}

pub(crate) fn sync_encode_surface(
    d: &Driver,
    surface_id: sys::VASurfaceID,
    timeout: Option<Duration>,
) -> sys::VAStatus {
    sync_pending_encode(d, None, Some(surface_id), timeout)
}

pub(crate) fn is_surface_encoding(d: &Driver, surface_id: sys::VASurfaceID) -> bool {
    if find_pending_encode_ctx(d, None, Some(surface_id)).is_some() {
        let _ = sync_pending_encode(d, None, Some(surface_id), Some(Duration::ZERO));
    }
    find_pending_encode_ctx(d, None, Some(surface_id)).is_some()
}
