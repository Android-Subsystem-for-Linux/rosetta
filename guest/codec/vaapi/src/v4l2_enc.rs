//! V4L2 M2M stateful hardware video encoder client over `/dev/video33`.

use crate::{
    caps::Codec,
    encode_params::{
        BitrateMode, EncSessionParams, h264_level_idc_to_v4l2, hevc_level_idc_to_v4l2,
        scan_annexb_nalus,
    },
    os::RawMmap,
    sys,
    v4l2::{ENCODER_DEV, V4l2Color, io_err_to_errno, requeue_capture_fd, xioctl, zeroed},
};
use asl_foundation::sync::MutexUnpoisonExt;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    fs::{Mode, OFlags, open},
    io::Errno,
    mm::ProtFlags,
};
use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

const MAX_ENC_OUT_BUFS: u32 = 4;
const MAX_ENC_CAP_BUFS: u32 = 8;
const ENCODE_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_SLICE_NS: i64 = 50_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EncMemMode {
    Mmap,
    Dmabuf,
}

pub(crate) struct EncOpenConfig {
    pub profile: sys::VAProfile,
    pub out_fourcc: u32,
    pub in_fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub sizeimage: u32,
    pub mem_mode: EncMemMode,
    pub params: EncSessionParams,
    pub color: V4l2Color,
}

pub(crate) struct DmabufInput<'a> {
    pub fd: BorrowedFd<'a>,
    pub bytesused: u32,
    pub length: u32,
    pub data_offset: u32,
}

pub(crate) struct EncodedFrame {
    pub data: Vec<u8>,
}

struct EncOutSlot {
    mapping: Option<RawMmap>,
    in_use: bool,
}

enum CaptureStep {
    GotVcl,
    NeedMore,
    WouldBlock,
}

pub(crate) struct V4l2Encoder {
    fd: OwnedFd,
    codec: Codec,
    in_fourcc: u32,
    req_width: u32,
    req_height: u32,
    req_stride: u32,
    neg_height: u32,
    neg_stride: u32,
    mem_mode: EncMemMode,
    color: V4l2Color,
    cur_bitrate: u32,
    cur_fps: (u32, u32),
    out_slots: Vec<EncOutSlot>,
    cap_bufs: Vec<RawMmap>,
    /// Accumulates non-VCL CSD packets across capture dequeues until a VCL slice completes the frame.
    pending_bitstream: Vec<u8>,
}

pub(crate) struct V4l2EncoderHandle {
    inner: Mutex<V4l2Encoder>,
}

impl V4l2EncoderHandle {
    pub(crate) fn open(cfg: &EncOpenConfig) -> Result<Self, Errno> {
        Ok(Self {
            inner: Mutex::new(V4l2Encoder::open(cfg)?),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, V4l2Encoder> {
        self.inner.lock_unpoison()
    }
}

fn set_ext_ctrls(fd: &OwnedFd, pairs: &[(u32, i32)]) -> Result<(), Errno> {
    if pairs.is_empty() {
        return Ok(());
    }
    let mut ctrls = Vec::with_capacity(pairs.len());
    for &(id, val) in pairs {
        let mut c: sys::v4l2_ext_control = zeroed();
        c.id = id;
        c.__bindgen_anon_1 = sys::v4l2_ext_control__bindgen_ty_1 { value: val };
        ctrls.push(c);
    }
    let mut ext: sys::v4l2_ext_controls = zeroed();
    ext.__bindgen_anon_1.which = sys::V4L2_CTRL_WHICH_CUR_VAL;
    ext.count = ctrls.len() as u32;
    ext.controls = ctrls.as_mut_ptr();
    xioctl(fd, sys::ASL_VIDIOC_S_EXT_CTRLS, &mut ext)
}

fn set_ext_ctrl(fd: &OwnedFd, id: u32, value: i32) -> Result<(), Errno> {
    set_ext_ctrls(fd, &[(id, value)])
}

fn set_stream_parm_fps(fd: &OwnedFd, tpf_num: u32, tpf_den: u32) {
    let mut parm: sys::v4l2_streamparm = zeroed();
    parm.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    parm.parm.output.timeperframe.numerator = tpf_num.max(1);
    parm.parm.output.timeperframe.denominator = tpf_den.max(1);
    let _ = xioctl(fd, sys::ASL_VIDIOC_S_PARM, &mut parm);
}

fn h264_profile_to_v4l2(profile: sys::VAProfile) -> i32 {
    match profile {
        sys::VAProfileH264ConstrainedBaseline => {
            sys::V4L2_MPEG_VIDEO_H264_PROFILE_CONSTRAINED_BASELINE as i32
        }
        sys::VAProfileH264Baseline => sys::V4L2_MPEG_VIDEO_H264_PROFILE_BASELINE as i32,
        sys::VAProfileH264Main => sys::V4L2_MPEG_VIDEO_H264_PROFILE_MAIN as i32,
        _ => sys::V4L2_MPEG_VIDEO_H264_PROFILE_HIGH as i32,
    }
}

fn apply_initial_controls(fd: &OwnedFd, cfg: &EncOpenConfig) {
    let rc_mode = match cfg.params.bitrate_mode {
        BitrateMode::Cbr => sys::V4L2_MPEG_VIDEO_BITRATE_MODE_CBR as i32,
        BitrateMode::Vbr => sys::V4L2_MPEG_VIDEO_BITRATE_MODE_VBR as i32,
    };
    let core = [
        (
            sys::ASL_V4L2_CID_MPEG_VIDEO_BITRATE,
            cfg.params.bitrate.min(i32::MAX as u32) as i32,
        ),
        (sys::ASL_V4L2_CID_MPEG_VIDEO_BITRATE_MODE, rc_mode),
        (
            sys::ASL_V4L2_CID_MPEG_VIDEO_GOP_SIZE,
            cfg.params.gop_size.min(i32::MAX as u32) as i32,
        ),
        (
            sys::ASL_V4L2_CID_MPEG_VIDEO_PREPEND_SPSPPS_TO_IDR,
            i32::from(cfg.params.prepend_sps_pps),
        ),
    ];
    if set_ext_ctrls(fd, &core).is_err() {
        for &(id, val) in &core {
            let _ = set_ext_ctrl(fd, id, val);
        }
    }
    match cfg.params.codec {
        Codec::H264 => {
            let _ = set_ext_ctrl(
                fd,
                sys::ASL_V4L2_CID_MPEG_VIDEO_H264_PROFILE,
                h264_profile_to_v4l2(cfg.profile),
            );
            if let Some(lvl) = h264_level_idc_to_v4l2(cfg.params.h264_level_idc) {
                let _ = set_ext_ctrl(fd, sys::ASL_V4L2_CID_MPEG_VIDEO_H264_LEVEL, lvl);
            }
        }
        Codec::Hevc => {
            let _ = set_ext_ctrl(
                fd,
                sys::ASL_V4L2_CID_MPEG_VIDEO_HEVC_PROFILE,
                sys::V4L2_MPEG_VIDEO_HEVC_PROFILE_MAIN as i32,
            );
            if let Some(lvl) = hevc_level_idc_to_v4l2(cfg.params.hevc_level_idc) {
                let _ = set_ext_ctrl(fd, sys::ASL_V4L2_CID_MPEG_VIDEO_HEVC_LEVEL, lvl);
            }
        }
        Codec::Vp8 | Codec::Vp9 | Codec::Av1 => {}
    }
}

fn mmap_v4l2_plane(
    fd: &OwnedFd,
    buf_type: u32,
    index: u32,
    prot: ProtFlags,
) -> Result<RawMmap, Errno> {
    let mut pl: sys::v4l2_plane = zeroed();
    let mut q: sys::v4l2_buffer = zeroed();
    q.type_ = buf_type;
    q.memory = sys::V4L2_MEMORY_MMAP;
    q.index = index;
    q.length = 1;
    q.m.planes = &mut pl;
    xioctl(fd, sys::ASL_VIDIOC_QUERYBUF, &mut q)?;
    // SAFETY: `pl` was populated by `VIDIOC_QUERYBUF` for `V4L2_MEMORY_MMAP`.
    let offset = unsafe { pl.m.mem_offset };
    // SAFETY: maps the driver-allocated V4L2 slot described by `VIDIOC_QUERYBUF`.
    unsafe { RawMmap::map_shared(fd.as_fd(), pl.length as usize, prot, u64::from(offset)) }
        .map_err(|err| io_err_to_errno(&err))
}

fn setup_output_queue(fd: &OwnedFd, mem_mode: EncMemMode) -> Result<Vec<EncOutSlot>, Errno> {
    let memory = match mem_mode {
        EncMemMode::Mmap => sys::V4L2_MEMORY_MMAP,
        EncMemMode::Dmabuf => sys::V4L2_MEMORY_DMABUF,
    };
    let mut req: sys::v4l2_requestbuffers = zeroed();
    req.count = MAX_ENC_OUT_BUFS;
    req.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    req.memory = memory;
    xioctl(fd, sys::ASL_VIDIOC_REQBUFS, &mut req)?;
    if req.count == 0 {
        return Err(Errno::NOMEM);
    }
    let count = req.count.min(MAX_ENC_OUT_BUFS);
    let mut slots = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mapping = if mem_mode == EncMemMode::Mmap {
            Some(mmap_v4l2_plane(
                fd,
                sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE,
                i,
                ProtFlags::READ | ProtFlags::WRITE,
            )?)
        } else {
            None
        };
        slots.push(EncOutSlot {
            mapping,
            in_use: false,
        });
    }
    Ok(slots)
}

fn setup_capture_queue(fd: &OwnedFd) -> Result<Vec<RawMmap>, Errno> {
    let mut req: sys::v4l2_requestbuffers = zeroed();
    req.count = MAX_ENC_CAP_BUFS;
    req.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    req.memory = sys::V4L2_MEMORY_MMAP;
    xioctl(fd, sys::ASL_VIDIOC_REQBUFS, &mut req)?;
    if req.count == 0 {
        return Err(Errno::NOMEM);
    }
    let count = req.count.min(MAX_ENC_CAP_BUFS);
    let mut bufs = Vec::with_capacity(count as usize);
    for i in 0..count {
        let map = mmap_v4l2_plane(
            fd,
            sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE,
            i,
            ProtFlags::READ,
        )?;
        requeue_capture_fd(fd, i)?;
        bufs.push(map);
    }
    Ok(bufs)
}

impl V4l2Encoder {
    pub(crate) fn open(cfg: &EncOpenConfig) -> Result<Self, Errno> {
        let fd = open(
            ENCODER_DEV,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;

        let cap_size = cfg
            .width
            .saturating_mul(cfg.height)
            .saturating_mul(3)
            .checked_div(2)
            .unwrap_or(2 * 1024 * 1024)
            .clamp(2 * 1024 * 1024, 16 * 1024 * 1024);
        let mut cfmt: sys::v4l2_format = zeroed();
        cfmt.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        // SAFETY: `cfmt.type_` is `VIDEO_CAPTURE_MPLANE`, selecting `pix_mp`.
        unsafe {
            cfmt.fmt.pix_mp.width = cfg.width;
            cfmt.fmt.pix_mp.height = cfg.height;
            cfmt.fmt.pix_mp.pixelformat = cfg.out_fourcc;
            cfmt.fmt.pix_mp.num_planes = 1;
            cfmt.fmt.pix_mp.plane_fmt[0].sizeimage = cap_size;
        }
        xioctl(&fd, sys::ASL_VIDIOC_S_FMT, &mut cfmt)?;

        let mut ofmt: sys::v4l2_format = zeroed();
        ofmt.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        // SAFETY: `ofmt.type_` is `VIDEO_OUTPUT_MPLANE`, selecting `pix_mp`.
        unsafe {
            ofmt.fmt.pix_mp.width = cfg.width;
            ofmt.fmt.pix_mp.height = cfg.height;
            ofmt.fmt.pix_mp.pixelformat = cfg.in_fourcc;
            ofmt.fmt.pix_mp.num_planes = 1;
            ofmt.fmt.pix_mp.plane_fmt[0].bytesperline = cfg.stride;
            ofmt.fmt.pix_mp.plane_fmt[0].sizeimage = cfg.sizeimage;
            ofmt.fmt.pix_mp.colorspace = cfg.color.colorspace;
            ofmt.fmt.pix_mp.__bindgen_anon_1.ycbcr_enc = cfg.color.ycbcr_enc;
            ofmt.fmt.pix_mp.quantization = cfg.color.quantization;
            ofmt.fmt.pix_mp.xfer_func = cfg.color.xfer_func;
        }
        xioctl(&fd, sys::ASL_VIDIOC_S_FMT, &mut ofmt)?;
        // SAFETY: `ofmt.type_` is `VIDEO_OUTPUT_MPLANE`, selecting `pix_mp`.
        let neg_mp = unsafe { ofmt.fmt.pix_mp };
        let neg_height = if neg_mp.height > 0 {
            neg_mp.height
        } else {
            cfg.height
        };
        let neg_stride = if neg_mp.plane_fmt[0].bytesperline > 0 {
            neg_mp.plane_fmt[0].bytesperline
        } else {
            cfg.stride
        };

        let (tpf_num, tpf_den) = cfg.params.v4l2_timeperframe();
        set_stream_parm_fps(&fd, tpf_num, tpf_den);
        apply_initial_controls(&fd, cfg);

        let out_slots = setup_output_queue(&fd, cfg.mem_mode)?;
        let cap_bufs = setup_capture_queue(&fd)?;

        let mut out_type = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        let mut cap_type = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        xioctl(&fd, sys::ASL_VIDIOC_STREAMON, &mut out_type)?;
        xioctl(&fd, sys::ASL_VIDIOC_STREAMON, &mut cap_type)?;

        Ok(Self {
            fd,
            codec: cfg.params.codec,
            in_fourcc: cfg.in_fourcc,
            req_width: cfg.width,
            req_height: cfg.height,
            req_stride: cfg.stride,
            neg_height,
            neg_stride,
            mem_mode: cfg.mem_mode,
            color: cfg.color,
            cur_bitrate: cfg.params.bitrate,
            cur_fps: (cfg.params.fps_num, cfg.params.fps_den),
            out_slots,
            cap_bufs,
            pending_bitstream: Vec::new(),
        })
    }

    pub(crate) fn matches(
        &self,
        in_fourcc: u32,
        width: u32,
        height: u32,
        stride: u32,
        mem_mode: EncMemMode,
        color: V4l2Color,
    ) -> bool {
        self.in_fourcc == in_fourcc
            && self.req_width == width
            && self.req_height == height
            && self.req_stride == stride
            && self.mem_mode == mem_mode
            && self.color == color
    }

    fn memory_type(&self) -> u32 {
        match self.mem_mode {
            EncMemMode::Mmap => sys::V4L2_MEMORY_MMAP,
            EncMemMode::Dmabuf => sys::V4L2_MEMORY_DMABUF,
        }
    }

    fn apply_runtime_params(&mut self, params: &EncSessionParams, force_keyframe: bool) {
        if params.bitrate > 0
            && params.bitrate != self.cur_bitrate
            && set_ext_ctrl(
                &self.fd,
                sys::ASL_V4L2_CID_MPEG_VIDEO_BITRATE,
                params.bitrate.min(i32::MAX as u32) as i32,
            )
            .is_ok()
        {
            self.cur_bitrate = params.bitrate;
        }
        let fps = (params.fps_num, params.fps_den);
        if fps != self.cur_fps && fps.0 > 0 && fps.1 > 0 {
            let (tpf_num, tpf_den) = params.v4l2_timeperframe();
            set_stream_parm_fps(&self.fd, tpf_num, tpf_den);
            self.cur_fps = fps;
        }
        if force_keyframe {
            let _ = set_ext_ctrl(&self.fd, sys::ASL_V4L2_CID_MPEG_VIDEO_FORCE_KEY_FRAME, 1);
        }
    }

    fn reclaim_outputs(&mut self) {
        let memory = self.memory_type();
        loop {
            let mut pl: sys::v4l2_plane = zeroed();
            let mut buf: sys::v4l2_buffer = zeroed();
            buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            buf.memory = memory;
            buf.length = 1;
            buf.m.planes = &mut pl;
            if xioctl(&self.fd, sys::ASL_VIDIOC_DQBUF, &mut buf).is_err() {
                break;
            }
            if let Some(slot) = self.out_slots.get_mut(buf.index as usize) {
                slot.in_use = false;
            }
        }
    }

    fn acquire_output_slot(&mut self) -> Result<usize, Errno> {
        let deadline = Instant::now() + ENCODE_TIMEOUT;
        loop {
            self.reclaim_outputs();
            if let Some(idx) = self.out_slots.iter().position(|s| !s.in_use) {
                return Ok(idx);
            }
            if Instant::now() >= deadline {
                return Err(Errno::AGAIN);
            }
            let mut pfd = [PollFd::new(&self.fd, PollFlags::OUT | PollFlags::ERR)];
            let ts = Timespec {
                tv_sec: 0,
                tv_nsec: POLL_SLICE_NS,
            };
            let _ = poll(&mut pfd, Some(&ts));
            if pfd[0].revents().contains(PollFlags::ERR) {
                return Err(Errno::IO);
            }
        }
    }

    fn dequeue_capture_step(&self, bitstream: &mut Vec<u8>) -> Result<CaptureStep, Errno> {
        let mut pl: sys::v4l2_plane = zeroed();
        let mut buf: sys::v4l2_buffer = zeroed();
        buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        buf.memory = sys::V4L2_MEMORY_MMAP;
        buf.length = 1;
        buf.m.planes = &mut pl;
        match xioctl(&self.fd, sys::ASL_VIDIOC_DQBUF, &mut buf) {
            Ok(()) => {
                let cap_idx = buf.index as usize;
                let used = pl.bytesused as usize;
                let off = pl.data_offset as usize;
                if let Some(map) = self.cap_bufs.get(cap_idx)
                    && used > 0
                    && off < used
                    && used <= map.len()
                {
                    // SAFETY: `map` is mapped read-only for `map.len() >= used` bytes while owned
                    // by userspace between `DQBUF` and `QBUF`.
                    let slice =
                        unsafe { std::slice::from_raw_parts(map.as_u8_ptr().add(off), used - off) };
                    bitstream.extend_from_slice(slice);
                }
                let _ = requeue_capture_fd(&self.fd, buf.index);
                if scan_annexb_nalus(self.codec, bitstream).1 {
                    Ok(CaptureStep::GotVcl)
                } else if used == 0 && (buf.flags & sys::V4L2_BUF_FLAG_LAST) != 0 {
                    Err(Errno::PIPE)
                } else {
                    Ok(CaptureStep::NeedMore)
                }
            }
            Err(Errno::AGAIN) => Ok(CaptureStep::WouldBlock),
            Err(err) => Err(err),
        }
    }

    fn drain_ready_encoded(&mut self) -> Result<Vec<EncodedFrame>, Errno> {
        let mut ready = Vec::new();
        loop {
            let mut buf = std::mem::take(&mut self.pending_bitstream);
            match self.dequeue_capture_step(&mut buf) {
                Ok(CaptureStep::GotVcl) => {
                    ready.push(EncodedFrame { data: buf });
                }
                Ok(CaptureStep::NeedMore) => {
                    self.pending_bitstream = buf;
                }
                Ok(CaptureStep::WouldBlock) => {
                    self.pending_bitstream = buf;
                    break;
                }
                Err(err) => {
                    self.pending_bitstream = buf;
                    if ready.is_empty() {
                        return Err(err);
                    }
                    break;
                }
            }
        }
        Ok(ready)
    }

    /// Waits up to `timeout` for the next complete VCL encoded frame from `/dev/video33` without
    /// coupling output completion to input submission (`vaEndPicture`), enabling multi-frame
    /// encoder pipelining.
    pub(crate) fn poll_encoded_frame(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<EncodedFrame>, Errno> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            self.reclaim_outputs();
            let mut buf = std::mem::take(&mut self.pending_bitstream);
            match self.dequeue_capture_step(&mut buf) {
                Ok(CaptureStep::GotVcl) => return Ok(Some(EncodedFrame { data: buf })),
                Ok(CaptureStep::NeedMore) => {
                    self.pending_bitstream = buf;
                    continue;
                }
                Ok(CaptureStep::WouldBlock) => {
                    self.pending_bitstream = buf;
                }
                Err(err) => {
                    self.pending_bitstream = buf;
                    return Err(err);
                }
            }
            if timeout == Some(Duration::ZERO) {
                return Ok(None);
            }
            let wait_ns = match deadline {
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Ok(None);
                    }
                    (dl - now).as_nanos().min(POLL_SLICE_NS as u128) as i64
                }
                None => POLL_SLICE_NS,
            };
            let mut pfd = [PollFd::new(&self.fd, PollFlags::IN | PollFlags::ERR)];
            let ts = Timespec {
                tv_sec: 0,
                tv_nsec: wait_ns,
            };
            let _ = poll(&mut pfd, Some(&ts));
            if pfd[0].revents().contains(PollFlags::ERR) {
                return Err(Errno::IO);
            }
        }
    }

    fn wait_for_output_consumed(&mut self, out_slot: usize) -> Result<Vec<EncodedFrame>, Errno> {
        let deadline = Instant::now() + ENCODE_TIMEOUT;
        let mut ready = Vec::new();
        loop {
            self.reclaim_outputs();
            ready.extend(self.drain_ready_encoded()?);
            if !self.out_slots[out_slot].in_use {
                return Ok(ready);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Errno::TIMEDOUT);
            }
            let wait_ns = (deadline - now).as_nanos().min(POLL_SLICE_NS as u128) as i64;
            let mut pfd = [PollFd::new(
                &self.fd,
                PollFlags::OUT | PollFlags::IN | PollFlags::ERR,
            )];
            let ts = Timespec {
                tv_sec: 0,
                tv_nsec: wait_ns,
            };
            let _ = poll(&mut pfd, Some(&ts));
            if pfd[0].revents().contains(PollFlags::ERR) {
                return Err(Errno::IO);
            }
        }
    }

    fn queue_output_plane(
        &mut self,
        idx: usize,
        mut pl: sys::v4l2_plane,
        pts_us: i64,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, Errno> {
        let mut buf: sys::v4l2_buffer = zeroed();
        buf.index = idx as u32;
        buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        buf.memory = self.memory_type();
        buf.length = 1;
        buf.m.planes = &mut pl;
        buf.timestamp.tv_sec = pts_us.div_euclid(1_000_000);
        buf.timestamp.tv_usec = pts_us.rem_euclid(1_000_000);
        if force_keyframe {
            buf.flags |= sys::V4L2_BUF_FLAG_KEYFRAME;
        }
        xioctl(&self.fd, sys::ASL_VIDIOC_QBUF, &mut buf)?;
        self.out_slots[idx].in_use = true;
        // Wait only for input consumption (`DQBUF(OUTPUT)`) so decoded/external dmabuf pins
        // release safely without deadlocking pipelined multi-frame encoders on capture output.
        self.wait_for_output_consumed(idx)
    }

    pub(crate) fn encode_dmabuf(
        &mut self,
        input: &DmabufInput<'_>,
        pts_us: i64,
        params: &EncSessionParams,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, Errno> {
        self.apply_runtime_params(params, force_keyframe);
        let idx = self.acquire_output_slot()?;
        let mut pl: sys::v4l2_plane = zeroed();
        pl.bytesused = input.bytesused;
        pl.length = input.length.max(input.bytesused);
        pl.data_offset = input.data_offset;
        pl.m.fd = input.fd.as_raw_fd();
        self.queue_output_plane(idx, pl, pts_us, force_keyframe)
    }

    pub(crate) fn encode_mmap<F>(
        &mut self,
        pts_us: i64,
        params: &EncSessionParams,
        force_keyframe: bool,
        fill_fn: F,
    ) -> Result<Vec<EncodedFrame>, Errno>
    where
        F: FnOnce(&mut [u8], u32, u32) -> Result<u32, Errno>,
    {
        self.apply_runtime_params(params, force_keyframe);
        let idx = self.acquire_output_slot()?;
        let (neg_stride, neg_height) = (self.neg_stride, self.neg_height);
        let (bytesused, mapping_len) = {
            let map = self.out_slots[idx].mapping.as_mut().ok_or(Errno::INVAL)?;
            // SAFETY: `map` is mapped read-write for `map.len()` bytes and `in_use == false`.
            let dst = unsafe { std::slice::from_raw_parts_mut(map.as_u8_ptr(), map.len()) };
            (fill_fn(dst, neg_stride, neg_height)?, map.len())
        };
        let mut pl: sys::v4l2_plane = zeroed();
        pl.bytesused = bytesused;
        pl.length = mapping_len as u32;
        self.queue_output_plane(idx, pl, pts_us, force_keyframe)
    }
}

impl Drop for V4l2Encoder {
    fn drop(&mut self) {
        let mut out_type = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        let mut cap_type = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        let _ = xioctl(&self.fd, sys::ASL_VIDIOC_STREAMOFF, &mut out_type);
        let _ = xioctl(&self.fd, sys::ASL_VIDIOC_STREAMOFF, &mut cap_type);
    }
}
