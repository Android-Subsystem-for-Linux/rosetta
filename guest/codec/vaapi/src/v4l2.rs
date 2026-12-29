//! V4L2 M2M stateful decoder client (`/dev/video32`) and dual decode/encode capability probing.

use crate::{
    caps::{Codec, DecCaps, DriverCaps, EncCaps},
    os::{RawMmap, ioctl_retry},
    sys,
};
use asl_foundation::sync::MutexUnpoisonExt;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::{AsFd, FromRawFd, OwnedFd},
    fs::{Mode, OFlags, open},
    io::Errno,
    mm::ProtFlags,
};
use std::{
    ffi::CStr,
    mem::MaybeUninit,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

pub(crate) const DECODER_DEV: &CStr = c"/dev/video32";
pub(crate) const ENCODER_DEV: &CStr = c"/dev/video33";

const MAX_OUT_BUFS: u32 = 6;
const MAX_CAP_BUFS: u32 = 32;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct V4l2Color {
    pub colorspace: u32,
    pub ycbcr_enc: u8,
    pub quantization: u8,
    pub xfer_func: u8,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct V4l2Frame {
    pub cap_index: u32,
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub offset_y: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub sizeimage: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    pub fourcc: u32,
    pub color: V4l2Color,
}

pub(crate) enum DequeueResult {
    Frame(V4l2Frame),
    WouldBlock,
    EosOrError,
}

struct OutBuf {
    mapping: RawMmap,
    in_use: bool,
}

pub(crate) struct V4l2Decoder {
    fd: Arc<OwnedFd>,
    geometry_synced: bool,
    cap_fourcc: u32,
    cap_width: u32,
    cap_height: u32,
    cap_stride_y: u32,
    cap_sizeimage: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    cap_color: V4l2Color,
    out_bufs: Vec<OutBuf>,
}

/// Thread-safe handle to a V4L2 decoder that keeps capture `QBUF`/`EXPBUF` ioctls lock-free
/// relative to `submit_frame`/`dequeue_frame`, avoiding lock-order inversions with `DriverState`.
pub(crate) struct V4l2DecoderHandle {
    fd: Arc<OwnedFd>,
    inner: Mutex<V4l2Decoder>,
}

impl V4l2DecoderHandle {
    pub(crate) fn open(
        out_fourcc: u32,
        cap_fourcc: u32,
        width: u32,
        height: u32,
        cap_slots: u32,
    ) -> Result<Self, Errno> {
        let dec = V4l2Decoder::open(out_fourcc, cap_fourcc, width, height, cap_slots)?;
        let fd = Arc::clone(&dec.fd);
        Ok(Self {
            fd,
            inner: Mutex::new(dec),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, V4l2Decoder> {
        self.inner.lock_unpoison()
    }

    pub(crate) fn requeue_capture(&self, cap_index: u32) -> Result<(), Errno> {
        requeue_capture_fd(&self.fd, cap_index)
    }

    pub(crate) fn export_capture_dmabuf(&self, cap_index: u32) -> Result<OwnedFd, Errno> {
        export_capture_dmabuf_fd(&self.fd, cap_index)
    }
}

pub(crate) fn io_err_to_errno(err: &std::io::Error) -> Errno {
    Errno::from_raw_os_error(err.raw_os_error().unwrap_or(libc::EIO))
}

pub(crate) fn xioctl<T>(fd: &OwnedFd, req: libc::c_ulong, arg: &mut T) -> Result<(), Errno> {
    // SAFETY: `fd` is a valid open V4L2/dma-buf descriptor and `arg` matches the kernel ABI for `req`.
    unsafe { ioctl_retry(fd.as_fd(), req, arg, false) }.map_err(|err| io_err_to_errno(&err))
}

pub(crate) fn dmabuf_sync(fd: &OwnedFd, flags: u64) -> Result<(), Errno> {
    let mut sync = sys::dma_buf_sync { flags };
    xioctl(fd, sys::ASL_DMA_BUF_IOCTL_SYNC, &mut sync)
}

pub(crate) fn zeroed<T>() -> T {
    // SAFETY: All V4L2 C ABI structs are POD types where all-zero is a valid representation.
    unsafe { MaybeUninit::zeroed().assume_init() }
}

pub(crate) fn query_max_size(fd: &OwnedFd, fourcc: u32) -> (u32, u32) {
    let mut fs: sys::v4l2_frmsizeenum = zeroed();
    fs.index = 0;
    fs.pixel_format = fourcc;
    if xioctl(fd, sys::ASL_VIDIOC_ENUM_FRAMESIZES, &mut fs).is_ok()
        && fs.type_ == sys::V4L2_FRMSIZE_TYPE_STEPWISE
    {
        // SAFETY: `fs.type_ == V4L2_FRMSIZE_TYPE_STEPWISE` selects the `stepwise` union field.
        let sw = unsafe { fs.__bindgen_anon_1.stepwise };
        (sw.max_width, sw.max_height)
    } else {
        (3840, 2160)
    }
}

fn open_m2m_device(path: &CStr) -> Option<OwnedFd> {
    let fd = open(
        path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let mut cap: sys::v4l2_capability = zeroed();
    xioctl(&fd, sys::ASL_VIDIOC_QUERYCAP, &mut cap).ok()?;
    let dev_caps = if (cap.capabilities & sys::V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    if (dev_caps & sys::V4L2_CAP_VIDEO_M2M_MPLANE) == 0 || (dev_caps & sys::V4L2_CAP_STREAMING) == 0
    {
        return None;
    }
    Some(fd)
}

fn probe_decoder_caps() -> DecCaps {
    let Some(fd) = open_m2m_device(DECODER_DEV) else {
        return DecCaps::default();
    };
    let mut out = DecCaps::default();
    for i in 0..32u32 {
        let mut fm: sys::v4l2_fmtdesc = zeroed();
        fm.index = i;
        fm.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        if xioctl(&fd, sys::ASL_VIDIOC_ENUM_FMT, &mut fm).is_err() {
            break;
        }
        let codec = match fm.pixelformat {
            f if f == sys::ASL_V4L2_PIX_FMT_H264 => Some(Codec::H264),
            f if f == sys::ASL_V4L2_PIX_FMT_HEVC => Some(Codec::Hevc),
            f if f == sys::ASL_V4L2_PIX_FMT_VP8 => Some(Codec::Vp8),
            f if f == sys::ASL_V4L2_PIX_FMT_VP9 => Some(Codec::Vp9),
            f if f == sys::ASL_V4L2_PIX_FMT_AV1 => Some(Codec::Av1),
            _ => None,
        };
        if let Some(c) = codec {
            out.codecs[c as usize] = Some(query_max_size(&fd, fm.pixelformat));
        }
    }
    for i in 0..16u32 {
        let mut fm: sys::v4l2_fmtdesc = zeroed();
        fm.index = i;
        fm.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        if xioctl(&fd, sys::ASL_VIDIOC_ENUM_FMT, &mut fm).is_err() {
            break;
        }
        if fm.pixelformat == sys::ASL_V4L2_PIX_FMT_P010 {
            out.has_p010 = true;
        }
    }
    out
}

fn probe_encoder_caps() -> EncCaps {
    let Some(fd) = open_m2m_device(ENCODER_DEV) else {
        return EncCaps::default();
    };
    let mut out = EncCaps::default();
    for i in 0..32u32 {
        let mut fm: sys::v4l2_fmtdesc = zeroed();
        fm.index = i;
        fm.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        if xioctl(&fd, sys::ASL_VIDIOC_ENUM_FMT, &mut fm).is_err() {
            break;
        }
        if fm.pixelformat == sys::ASL_V4L2_PIX_FMT_H264 {
            out.h264 = Some(query_max_size(&fd, fm.pixelformat));
        } else if fm.pixelformat == sys::ASL_V4L2_PIX_FMT_HEVC {
            out.hevc = Some(query_max_size(&fd, fm.pixelformat));
        }
    }
    for i in 0..32u32 {
        let mut fm: sys::v4l2_fmtdesc = zeroed();
        fm.index = i;
        fm.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        if xioctl(&fd, sys::ASL_VIDIOC_ENUM_FMT, &mut fm).is_err() {
            break;
        }
        match fm.pixelformat {
            f if f == sys::ASL_V4L2_PIX_FMT_NV12 || f == sys::ASL_V4L2_PIX_FMT_NV12M => {
                out.inputs.nv12 = true;
            }
            f if f == sys::ASL_V4L2_PIX_FMT_ABGR32 => out.inputs.abgr32 = true,
            f if f == sys::ASL_V4L2_PIX_FMT_XBGR32 => out.inputs.xbgr32 = true,
            f if f == sys::ASL_V4L2_PIX_FMT_ARGB32 => out.inputs.argb32 = true,
            f if f == sys::ASL_V4L2_PIX_FMT_XRGB32 => out.inputs.xrgb32 = true,
            f if f == sys::ASL_V4L2_PIX_FMT_RGBA32 => out.inputs.rgba32 = true,
            f if f == sys::ASL_V4L2_PIX_FMT_RGBX32 => out.inputs.rgbx32 = true,
            _ => {}
        }
    }
    out
}

/// Probes `/dev/video32` (decode) and `/dev/video33` (encode); succeeds if either reports >= 1 codec.
pub(crate) fn probe_caps() -> Option<DriverCaps> {
    let caps = DriverCaps {
        dec: probe_decoder_caps(),
        enc: probe_encoder_caps(),
    };
    caps.any().then_some(caps)
}

pub(crate) fn requeue_capture_fd(fd: &OwnedFd, cap_index: u32) -> Result<(), Errno> {
    let mut pl: sys::v4l2_plane = zeroed();
    let mut buf: sys::v4l2_buffer = zeroed();
    buf.index = cap_index;
    buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    buf.memory = sys::V4L2_MEMORY_MMAP;
    buf.length = 1;
    buf.m.planes = &mut pl;
    xioctl(fd, sys::ASL_VIDIOC_QBUF, &mut buf)
}

fn export_capture_dmabuf_fd(fd: &OwnedFd, cap_index: u32) -> Result<OwnedFd, Errno> {
    let mut exp: sys::v4l2_exportbuffer = zeroed();
    exp.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    exp.index = cap_index;
    exp.plane = 0;
    exp.flags = (libc::O_CLOEXEC | libc::O_RDONLY) as u32;
    xioctl(fd, sys::ASL_VIDIOC_EXPBUF, &mut exp)?;
    // SAFETY: `VIDIOC_EXPBUF` succeeded and returned a fresh owned file descriptor in `exp.fd`.
    Ok(unsafe { OwnedFd::from_raw_fd(exp.fd) })
}

impl V4l2Decoder {
    pub(crate) fn open(
        out_fourcc: u32,
        cap_fourcc: u32,
        width: u32,
        height: u32,
        cap_slots: u32,
    ) -> Result<Self, Errno> {
        let fd = open(
            DECODER_DEV,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;

        let mut sub: sys::v4l2_event_subscription = zeroed();
        sub.type_ = sys::V4L2_EVENT_SOURCE_CHANGE;
        let _ = xioctl(&fd, sys::ASL_VIDIOC_SUBSCRIBE_EVENT, &mut sub);

        let mut ofmt: sys::v4l2_format = zeroed();
        ofmt.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        // SAFETY: `ofmt.type_` is `VIDEO_OUTPUT_MPLANE`, selecting `pix_mp`.
        unsafe {
            ofmt.fmt.pix_mp.width = width;
            ofmt.fmt.pix_mp.height = height;
            ofmt.fmt.pix_mp.pixelformat = out_fourcc;
            ofmt.fmt.pix_mp.num_planes = 1;
            ofmt.fmt.pix_mp.plane_fmt[0].sizeimage = 2 * 1024 * 1024;
        }
        xioctl(&fd, sys::ASL_VIDIOC_S_FMT, &mut ofmt)?;

        let mut cfmt: sys::v4l2_format = zeroed();
        cfmt.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        cfmt.fmt.pix_mp.width = width;
        cfmt.fmt.pix_mp.height = height;
        cfmt.fmt.pix_mp.pixelformat = cap_fourcc;
        cfmt.fmt.pix_mp.num_planes = 1;
        xioctl(&fd, sys::ASL_VIDIOC_S_FMT, &mut cfmt)?;

        let out_bufs = Self::setup_queues(&fd, cap_slots)?;
        let mut dec = Self {
            fd: Arc::new(fd),
            geometry_synced: false,
            cap_fourcc,
            cap_width: width,
            cap_height: height,
            cap_stride_y: width,
            cap_sizeimage: 0,
            crop_x: 0,
            crop_y: 0,
            crop_w: width,
            crop_h: height,
            cap_color: V4l2Color::default(),
            out_bufs,
        };
        dec.refresh_capture_geometry();
        Ok(dec)
    }

    fn setup_queues(fd: &OwnedFd, cap_slots: u32) -> Result<Vec<OutBuf>, Errno> {
        let mut req: sys::v4l2_requestbuffers = zeroed();
        req.count = MAX_OUT_BUFS;
        req.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        req.memory = sys::V4L2_MEMORY_MMAP;
        xioctl(fd, sys::ASL_VIDIOC_REQBUFS, &mut req)?;
        if req.count == 0 {
            return Err(Errno::NOMEM);
        }
        let out_count = req.count.min(MAX_OUT_BUFS);
        let mut out_bufs = Vec::with_capacity(out_count as usize);
        for i in 0..out_count {
            let mut pl: sys::v4l2_plane = zeroed();
            let mut q: sys::v4l2_buffer = zeroed();
            q.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            q.memory = sys::V4L2_MEMORY_MMAP;
            q.index = i;
            q.length = 1;
            q.m.planes = &mut pl;
            xioctl(fd, sys::ASL_VIDIOC_QUERYBUF, &mut q)?;
            // SAFETY: `pl` was populated by `VIDIOC_QUERYBUF` for `V4L2_MEMORY_MMAP`.
            let offset = unsafe { pl.m.mem_offset };
            // SAFETY: maps the V4L2 driver-allocated output buffer described by `VIDIOC_QUERYBUF`.
            let mapping = unsafe {
                RawMmap::map_shared(
                    fd.as_fd(),
                    pl.length as usize,
                    ProtFlags::READ | ProtFlags::WRITE,
                    u64::from(offset),
                )
            }
            .map_err(|err| io_err_to_errno(&err))?;
            out_bufs.push(OutBuf {
                mapping,
                in_use: false,
            });
        }

        let mut creq: sys::v4l2_requestbuffers = zeroed();
        creq.count = cap_slots.clamp(8, MAX_CAP_BUFS);
        creq.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        creq.memory = sys::V4L2_MEMORY_MMAP;
        xioctl(fd, sys::ASL_VIDIOC_REQBUFS, &mut creq)?;
        if creq.count == 0 {
            return Err(Errno::NOMEM);
        }
        for i in 0..creq.count {
            requeue_capture_fd(fd, i)?;
        }

        let mut out_type = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        let mut cap_type = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        xioctl(fd, sys::ASL_VIDIOC_STREAMON, &mut out_type)?;
        xioctl(fd, sys::ASL_VIDIOC_STREAMON, &mut cap_type)?;
        Ok(out_bufs)
    }

    fn refresh_capture_geometry(&mut self) {
        let mut fmt: sys::v4l2_format = zeroed();
        fmt.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        if xioctl(&self.fd, sys::ASL_VIDIOC_G_FMT, &mut fmt).is_ok() {
            // SAFETY: `fmt.type_` is `VIDEO_CAPTURE_MPLANE`, selecting `pix_mp`.
            let mp = unsafe { fmt.fmt.pix_mp };
            self.cap_width = mp.width;
            self.cap_height = mp.height;
            self.cap_fourcc = mp.pixelformat;
            self.cap_stride_y = if mp.plane_fmt[0].bytesperline != 0 {
                mp.plane_fmt[0].bytesperline
            } else {
                mp.width
            };
            self.cap_sizeimage = mp.plane_fmt[0].sizeimage;
            // SAFETY: `ycbcr_enc` is the video YCbCr encoding view of the UAPI union.
            let ycbcr_enc = unsafe { mp.__bindgen_anon_1.ycbcr_enc };
            self.cap_color = V4l2Color {
                colorspace: mp.colorspace,
                ycbcr_enc,
                quantization: mp.quantization,
                xfer_func: mp.xfer_func,
            };
        }
        let mut sel: sys::v4l2_selection = zeroed();
        sel.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE;
        sel.target = sys::V4L2_SEL_TGT_COMPOSE;
        if xioctl(&self.fd, sys::ASL_VIDIOC_G_SELECTION, &mut sel).is_ok()
            && sel.r.width > 0
            && sel.r.height > 0
        {
            self.crop_x = sel.r.left.max(0) as u32;
            self.crop_y = sel.r.top.max(0) as u32;
            self.crop_w = sel.r.width;
            self.crop_h = sel.r.height;
        } else {
            self.crop_x = 0;
            self.crop_y = 0;
            self.crop_w = self.cap_width;
            self.crop_h = self.cap_height;
        }
    }

    fn drain_events(&mut self) {
        let mut ev: sys::v4l2_event = zeroed();
        while xioctl(&self.fd, sys::ASL_VIDIOC_DQEVENT, &mut ev).is_ok() {
            if ev.type_ == sys::V4L2_EVENT_SOURCE_CHANGE {
                self.refresh_capture_geometry();
            }
        }
    }

    fn reclaim_done_outputs(&mut self) {
        loop {
            let mut pl: sys::v4l2_plane = zeroed();
            let mut buf: sys::v4l2_buffer = zeroed();
            buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            buf.memory = sys::V4L2_MEMORY_MMAP;
            buf.length = 1;
            buf.m.planes = &mut pl;
            if xioctl(&self.fd, sys::ASL_VIDIOC_DQBUF, &mut buf).is_err() {
                break;
            }
            if let Some(slot) = self.out_bufs.get_mut(buf.index as usize) {
                slot.in_use = false;
            }
        }
    }

    pub(crate) fn submit_frame(
        &mut self,
        data: &[u8],
        pts_us: i64,
        keyframe: bool,
    ) -> Result<(), Errno> {
        let mut slot_idx = None;
        for _ in 0..200 {
            self.reclaim_done_outputs();
            if let Some(idx) = self.out_bufs.iter().position(|b| !b.in_use) {
                slot_idx = Some(idx);
                break;
            }
            let mut pfd = [PollFd::new(
                self.fd.as_ref(),
                PollFlags::OUT | PollFlags::PRI,
            )];
            let timeout = Timespec {
                tv_sec: 0,
                tv_nsec: 10_000_000,
            };
            let _ = poll(&mut pfd, Some(&timeout));
            if pfd[0].revents().contains(PollFlags::PRI) {
                self.drain_events();
            }
        }
        let idx = slot_idx.ok_or(Errno::AGAIN)?;
        let slot = &mut self.out_bufs[idx];
        if data.len() > slot.mapping.len() {
            return Err(Errno::MSGSIZE);
        }
        // SAFETY: `slot.mapping` is valid for `slot.mapping.len() >= data.len()` bytes and `slot.in_use` is false.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), slot.mapping.as_u8_ptr(), data.len());
        }

        let mut pl: sys::v4l2_plane = zeroed();
        let mut buf: sys::v4l2_buffer = zeroed();
        pl.bytesused = data.len() as u32;
        pl.length = slot.mapping.len() as u32;
        buf.index = idx as u32;
        buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        buf.memory = sys::V4L2_MEMORY_MMAP;
        buf.length = 1;
        buf.m.planes = &mut pl;
        buf.timestamp.tv_sec = pts_us.div_euclid(1_000_000);
        buf.timestamp.tv_usec = pts_us.rem_euclid(1_000_000);
        if keyframe {
            buf.flags |= sys::V4L2_BUF_FLAG_KEYFRAME;
        }
        xioctl(&self.fd, sys::ASL_VIDIOC_QBUF, &mut buf)?;
        self.out_bufs[idx].in_use = true;
        Ok(())
    }

    pub(crate) fn dequeue_frame(&mut self, mut timeout: Duration) -> DequeueResult {
        self.drain_events();
        self.reclaim_done_outputs();

        loop {
            let mut pl: sys::v4l2_plane = zeroed();
            let mut buf: sys::v4l2_buffer = zeroed();
            buf.type_ = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            buf.memory = sys::V4L2_MEMORY_MMAP;
            buf.length = 1;
            buf.m.planes = &mut pl;
            match xioctl(&self.fd, sys::ASL_VIDIOC_DQBUF, &mut buf) {
                Ok(()) => {
                    if pl.bytesused == 0 && (buf.flags & sys::V4L2_BUF_FLAG_LAST) != 0 {
                        let _ = requeue_capture_fd(&self.fd, buf.index);
                        return DequeueResult::EosOrError;
                    }
                    if !self.geometry_synced
                        || (pl.bytesused > 0 && pl.bytesused != self.cap_sizeimage)
                    {
                        self.refresh_capture_geometry();
                        self.geometry_synced = true;
                    }
                    let stride_uv = if self.cap_fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
                        self.cap_stride_y
                    } else {
                        self.cap_stride_y.div_ceil(2).saturating_mul(2)
                    };
                    return DequeueResult::Frame(V4l2Frame {
                        cap_index: buf.index,
                        pts_us: buf.timestamp.tv_sec * 1_000_000 + buf.timestamp.tv_usec,
                        width: self.cap_width,
                        height: self.cap_height,
                        offset_y: 0,
                        stride_y: self.cap_stride_y,
                        stride_uv,
                        uv_offset: self.cap_stride_y.saturating_mul(self.cap_height),
                        sizeimage: self.cap_sizeimage,
                        crop_x: self.crop_x,
                        crop_y: self.crop_y,
                        crop_w: self.crop_w,
                        crop_h: self.crop_h,
                        fourcc: self.cap_fourcc,
                        color: self.cap_color,
                    });
                }
                Err(Errno::AGAIN) if timeout.is_zero() => return DequeueResult::WouldBlock,
                Err(Errno::AGAIN) => {
                    let mut pfd = [PollFd::new(
                        self.fd.as_ref(),
                        PollFlags::IN | PollFlags::PRI,
                    )];
                    let ts = Timespec {
                        tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
                        tv_nsec: i64::from(timeout.subsec_nanos()),
                    };
                    match poll(&mut pfd, Some(&ts)) {
                        Ok(n) if n > 0 => {
                            let rev = pfd[0].revents();
                            if rev.contains(PollFlags::PRI) {
                                self.drain_events();
                            }
                            if rev.contains(PollFlags::ERR) {
                                return DequeueResult::EosOrError;
                            }
                            timeout = Duration::ZERO;
                        }
                        _ => return DequeueResult::WouldBlock,
                    }
                }
                Err(_) => return DequeueResult::EosOrError,
            }
        }
    }
}

impl Drop for V4l2Decoder {
    fn drop(&mut self) {
        let mut out_type = sys::V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        let mut cap_type = sys::V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        let _ = xioctl(&self.fd, sys::ASL_VIDIOC_STREAMOFF, &mut out_type);
        let _ = xioctl(&self.fd, sys::ASL_VIDIOC_STREAMOFF, &mut cap_type);
    }
}
