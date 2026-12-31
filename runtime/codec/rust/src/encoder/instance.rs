//! Hardware encoder instance orchestrating pre-registered input/capture `memfd` slots,
//! dedicated GL input worker, NDK `AMediaCodec`, and asynchronous bitstream output pairing.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex};

use asl_foundation::sync::MutexUnpoisonExt;
use asl_media::ahb_pool::{AhbPoolReceiver, AndroidAhbTransport};
use asl_media::egl_blitter::{AhbCacheKey, ColorMatrix};
use asl_media::mmap::RawMmap;
use asl_ndk_compat::ahb::OwnedAhb;
use log::warn;
use rustix::mm::ProtFlags;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::ahb_inbox::AhbFrameInbox;
use crate::encoder::cpu_blit::{CpuFrameLayout, RegisteredOutputSlot};
use crate::encoder::format::{
    align_clamp_dims, clamp_bitrate, color_matrix_for_encoder, compute_fps, gop_frames_to_seconds,
    map_bitrate_mode, resolve_cpu_slice_range, resolve_set_params, surface_output_color,
};
use crate::encoder::gl_worker::{
    EncInputJob, EncInputSource, EncoderGlWorker, GlWorkerCmd, GlWorkerConfig, SendWindow,
};
use crate::encoder::ndk_codec::{EncoderCreateConfig, OwnedMediaCodec};
use crate::encoder::output::{
    OutputTaskCmd, QueuedCapture, RegisteredCaptureSlot, run_output_task,
};
use crate::protocol::{
    ColorMeta, ENC_INPUT_FLAG_HAS_FENCE, ENC_INPUT_KIND_AHB_POOL, ENC_INPUT_KIND_LOCAL_FRAME,
    ENC_INPUT_KIND_MEMFD, EncCreateParams, EncQueueInputParams, EncSetParams, NativeVideoCodec,
    NativeVideoEncoderCap,
};
use crate::quota::InstancePermit;
use crate::server::CodecSignal;
use crate::store::LocalFrameStore;

/// Shared server dependencies injected into each encoder instance at creation time.
pub struct EncoderRuntimeDeps {
    pub frame_store: Arc<LocalFrameStore>,
    pub ahb_receiver: Arc<AhbPoolReceiver<AndroidAhbTransport>>,
    pub ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
    pub signal_tx: mpsc::UnboundedSender<CodecSignal>,
}

struct ResolvedCreateParams {
    codec: NativeVideoCodec,
    width: u32,
    height: u32,
    bitrate: i32,
    bitrate_mode: i32,
    fps: u32,
    i_frame_interval_secs: i32,
    color_matrix: ColorMatrix,
    output_color: ColorMeta,
    dataspace: i32,
}

fn resolve_create_params(
    req: &EncCreateParams,
    cap: &NativeVideoEncoderCap,
) -> Result<ResolvedCreateParams, i32> {
    let Some(codec) = NativeVideoCodec::from_wire_id(req.codec_id) else {
        return Err(-libc::ENOTSUP);
    };
    if !matches!(codec, NativeVideoCodec::H264 | NativeVideoCodec::Hevc) {
        return Err(-libc::ENOTSUP);
    }
    let (width, height) = align_clamp_dims(req.width, req.height, cap);
    let bitrate = clamp_bitrate(req.bitrate, cap);
    let fps = compute_fps(req.fps_num, req.fps_den, cap.max_fps);
    let i_frame_interval_secs = gop_frames_to_seconds(req.gop_size, fps);
    let bitrate_mode = map_bitrate_mode(req.bitrate_mode, cap);
    let color_matrix = color_matrix_for_encoder(req.color_standard, req.color_range, width, height);
    let output_color = surface_output_color(req.color_standard);
    let dataspace = output_color.to_android_dataspace(width as i32, height as i32);
    Ok(ResolvedCreateParams {
        codec,
        width,
        height,
        bitrate,
        bitrate_mode,
        fps,
        i_frame_interval_secs,
        color_matrix,
        output_color,
        dataspace,
    })
}

/// Active `/dev/video33` hardware encoder instance.
pub struct EncoderInstance {
    pub id: u64,
    cap: NativeVideoEncoderCap,
    codec: Mutex<Option<Arc<OwnedMediaCodec>>>,
    gl_worker: EncoderGlWorker,
    output_cmd_tx: mpsc::UnboundedSender<OutputTaskCmd>,
    output_task: AsyncMutex<Option<JoinHandle<()>>>,
    output_slots: Mutex<HashMap<u32, Arc<RegisteredOutputSlot>>>,
    capture_slots: Mutex<HashMap<u32, Arc<RegisteredCaptureSlot>>>,
    _permit: InstancePermit,
}

impl EncoderInstance {
    pub fn create(
        id: u64,
        req: &EncCreateParams,
        cap: NativeVideoEncoderCap,
        deps: EncoderRuntimeDeps,
        permit: InstancePermit,
    ) -> Result<Arc<Self>, i32> {
        let p = resolve_create_params(req, &cap)?;
        let create_cfg = EncoderCreateConfig {
            codec_name: &cap.codec_name,
            codec: p.codec,
            width: p.width,
            height: p.height,
            bitrate: p.bitrate,
            bitrate_mode: p.bitrate_mode,
            fps: p.fps,
            max_fps: cap.max_fps,
            i_frame_interval_secs: p.i_frame_interval_secs,
            profile: req.profile,
            level: req.level,
            color_standard: p.output_color.standard,
            color_transfer: p.output_color.transfer,
            color_range: p.output_color.range,
        };
        let (raw_codec, window, cb_rx) =
            OwnedMediaCodec::create_and_start(&create_cfg).map_err(|e| {
                warn!("encoder {id} create_and_start failed: {e}");
                -libc::EIO
            })?;
        let codec = Arc::new(raw_codec);

        let gl_worker = match EncoderGlWorker::spawn(GlWorkerConfig {
            encoder_id: id,
            width: p.width,
            height: p.height,
            color_matrix: p.color_matrix,
            dataspace: p.dataspace,
            codec: Arc::clone(&codec),
            window: SendWindow(window),
            frame_store: deps.frame_store,
            ahb_receiver: deps.ahb_receiver,
            ahb_inbox: deps.ahb_inbox,
            signal_tx: deps.signal_tx.clone(),
        }) {
            Ok(w) => w,
            Err((err, send_win)) => {
                warn!("encoder {id} GL worker init failed: {err}");
                // Strict teardown order: stop/delete `AMediaCodec` BEFORE releasing `ANativeWindow`.
                drop(codec);
                // SAFETY: `codec` has been stopped and deleted and no `EGLSurface` exists.
                unsafe { send_win.release() };
                return Err(-libc::EIO);
            }
        };

        let (output_cmd_tx, output_cmd_rx) = mpsc::unbounded_channel();
        let output_task = tokio::spawn(run_output_task(
            id,
            Arc::clone(&codec),
            req.prepend_sps_pps != 0,
            cb_rx,
            output_cmd_rx,
            deps.signal_tx,
        ));

        Ok(Arc::new(Self {
            id,
            cap,
            codec: Mutex::new(Some(codec)),
            gl_worker,
            output_cmd_tx,
            output_task: AsyncMutex::new(Some(output_task)),
            output_slots: Mutex::new(HashMap::new()),
            capture_slots: Mutex::new(HashMap::new()),
            _permit: permit,
        }))
    }

    pub fn register_output_slot(&self, slot_index: u32, size: u32, fd: &OwnedFd) -> i32 {
        if size == 0 {
            return -libc::EINVAL;
        }
        // SAFETY: `map_sealed_memfd` validates `F_SEAL_SHRINK | F_SEAL_GROW` and size; V4L2 output
        // slots are exclusively owned by the host while queued.
        let mmap = match unsafe {
            RawMmap::map_sealed_memfd(fd.as_fd(), size as usize, ProtFlags::READ)
        } {
            Ok(m) => m,
            Err(err) => {
                warn!(
                    "encoder {} register_output_slot({slot_index}) failed: {err}",
                    self.id
                );
                return -libc::EINVAL;
            }
        };
        self.output_slots
            .lock_unpoison()
            .insert(slot_index, Arc::new(RegisteredOutputSlot { mmap }));
        0
    }

    pub fn register_capture_slot(&self, slot_index: u32, size: u32, fd: &OwnedFd) -> i32 {
        if size == 0 {
            return -libc::EINVAL;
        }
        // SAFETY: `map_sealed_memfd` validates seals and size; V4L2 capture slots are exclusively
        // host-writable while queued.
        let mmap = match unsafe {
            RawMmap::map_sealed_memfd(
                fd.as_fd(),
                size as usize,
                ProtFlags::READ | ProtFlags::WRITE,
            )
        } {
            Ok(m) => m,
            Err(err) => {
                warn!(
                    "encoder {} register_capture_slot({slot_index}) failed: {err}",
                    self.id
                );
                return -libc::EINVAL;
            }
        };
        self.capture_slots.lock_unpoison().insert(
            slot_index,
            Arc::new(RegisteredCaptureSlot {
                mmap: Mutex::new(mmap),
            }),
        );
        0
    }

    pub fn queue_input(&self, req: &EncQueueInputParams, mut fds: Vec<OwnedFd>) -> i32 {
        let source = match req.input_kind {
            ENC_INPUT_KIND_LOCAL_FRAME => {
                if req.data_offset != 0 {
                    return -libc::EINVAL;
                }
                EncInputSource::LocalFrame {
                    frame_handle: req.local_frame_handle,
                    extra_acquire_fence: take_optional_fence(req.flags, &mut fds),
                }
            }
            ENC_INPUT_KIND_AHB_POOL => {
                if req.data_offset != 0 {
                    return -libc::EINVAL;
                }
                EncInputSource::AhbPool {
                    peer_channel_id: req.peer_channel_id,
                    pool_id: req.pool_id,
                    buf_id: req.buf_id,
                    generation: req.generation,
                    extra_acquire_fence: take_optional_fence(req.flags, &mut fds),
                }
            }
            ENC_INPUT_KIND_MEMFD => match self.build_memfd_input_source(req, &mut fds) {
                Ok(src) => src,
                Err(errno) => return errno,
            },
            _ => return -libc::EINVAL,
        };

        let job = EncInputJob {
            buf_index: req.buf_index,
            flags: req.flags,
            pts_us: req.pts_us,
            source,
        };
        if self.gl_worker.send(GlWorkerCmd::BlitInput(job)).is_err() {
            return -libc::EPIPE;
        }
        0
    }

    fn build_memfd_input_source(
        &self,
        req: &EncQueueInputParams,
        fds: &mut Vec<OwnedFd>,
    ) -> Result<EncInputSource, i32> {
        let layout = CpuFrameLayout {
            pixfmt: req.pixfmt,
            stride_y: req.stride_y,
            stride_uv: req.stride_uv,
            uv_offset: req.uv_offset,
        };
        if !fds.is_empty() {
            if (req.data_offset as usize)
                .checked_add(req.length as usize)
                .is_none_or(|n| n == 0)
            {
                return Err(-libc::EINVAL);
            }
            return Ok(EncInputSource::TransientMemfd {
                fd: fds.remove(0),
                data_offset: req.data_offset,
                length: req.length,
                layout,
            });
        }
        let Some(slot) = self
            .output_slots
            .lock_unpoison()
            .get(&req.buf_index)
            .cloned()
        else {
            return Err(-libc::EINVAL);
        };
        resolve_cpu_slice_range(slot.mmap.len(), req.data_offset, req.length)?;
        Ok(EncInputSource::RegisteredMemfd {
            slot,
            data_offset: req.data_offset,
            length: req.length,
            layout,
        })
    }

    pub fn queue_capture(&self, cap_index: u32) -> i32 {
        let Some(slot) = self.capture_slots.lock_unpoison().get(&cap_index).cloned() else {
            return -libc::EINVAL;
        };
        if self
            .output_cmd_tx
            .send(OutputTaskCmd::QueueCapture(QueuedCapture {
                cap_index,
                slot,
            }))
            .is_err()
        {
            return -libc::EPIPE;
        }
        0
    }

    pub fn set_params(&self, req: &EncSetParams) -> i32 {
        let Some(codec) = self.codec.lock_unpoison().clone() else {
            return -libc::EINVAL;
        };
        let p = match resolve_set_params(req, &self.cap) {
            Ok(p) => p,
            Err(errno) => return errno,
        };
        if let Err(err) = codec.set_parameters(p.bitrate, p.request_sync, p.operating_rate) {
            warn!("encoder {} set_params failed: {err}", self.id);
            return if p.operating_rate.is_some() && p.bitrate.is_none() && !p.request_sync {
                -libc::ENOTSUP
            } else {
                -libc::EIO
            };
        }
        0
    }

    /// Ensures all previously queued blits complete `eglSwapBuffers` before signaling EOS.
    pub async fn drain(&self) -> i32 {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self.gl_worker.send(GlWorkerCmd::Drain(ack_tx)).is_err() {
            return -libc::EPIPE;
        }
        match ack_rx.await {
            Ok(Ok(())) => 0,
            Ok(Err(err)) => {
                warn!("encoder {} drain failed: {err}", self.id);
                -libc::EIO
            }
            Err(_) => -libc::EPIPE,
        }
    }

    async fn drain_and_resume_output(&self) {
        let (resume_tx, resume_rx) = oneshot::channel();
        if self
            .output_cmd_tx
            .send(OutputTaskCmd::DrainAndResumeForStart(resume_tx))
            .is_ok()
        {
            let _ = resume_rx.await;
        }
    }

    pub async fn flush(&self) -> i32 {
        let (gl_tx, gl_rx) = oneshot::channel();
        if self
            .gl_worker
            .send(GlWorkerCmd::PauseForFlush(gl_tx))
            .is_ok()
        {
            let _ = gl_rx.await;
        }
        let (out_tx, out_rx) = oneshot::channel();
        if self
            .output_cmd_tx
            .send(OutputTaskCmd::PauseForFlush(out_tx))
            .is_ok()
        {
            let _ = out_rx.await;
        }
        let codec_opt = self.codec.lock_unpoison().clone();
        let status = if let Some(codec) = codec_opt {
            match codec.flush() {
                Ok(()) => {
                    // Drain stale pre-flush callbacks and unpause output task BEFORE restarting
                    // `AMediaCodec` so fresh post-flush CSD/keyframe callbacks are preserved.
                    self.drain_and_resume_output().await;
                    match codec.start_after_flush() {
                        Ok(()) => 0,
                        Err(err) => {
                            warn!("encoder {} start_after_flush failed: {err}", self.id);
                            -libc::EIO
                        }
                    }
                }
                Err(err) => {
                    warn!("encoder {} flush failed: {err}", self.id);
                    self.drain_and_resume_output().await;
                    -libc::EIO
                }
            }
        } else {
            self.drain_and_resume_output().await;
            -libc::EINVAL
        };
        let _ = self.gl_worker.send(GlWorkerCmd::ResumeAfterFlush);
        status
    }

    pub fn evict_ahb_cache(&self, key: AhbCacheKey) {
        let _ = self.gl_worker.send(GlWorkerCmd::EvictAhb(key));
    }

    /// Strict teardown order:
    /// 1. Pause GL worker (drops its `Arc<OwnedMediaCodec>`, keeps `EGLSurface` & `ANativeWindow`).
    /// 2. Stop & join output task (drops its `Arc<OwnedMediaCodec>`).
    /// 3. Drop final `Arc<OwnedMediaCodec>` -> `AMediaCodec_stop` + `AMediaCodec_delete`.
    /// 4. Signal GL worker `DestroySurface` & join -> `eglDestroySurface`, drop `EglBlitter`,
    ///    `ANativeWindow_release`.
    pub async fn destroy(&self) {
        self.gl_worker.pause_for_codec_delete().await;

        let _ = self.output_cmd_tx.send(OutputTaskCmd::Stop);
        if let Some(handle) = self.output_task.lock().await.take() {
            let _ = handle.await;
        }

        // Drops the final `Arc<OwnedMediaCodec>`, stopping and deleting the NDK codec cleanly.
        let codec_opt = self.codec.lock_unpoison().take();
        drop(codec_opt);

        self.gl_worker.destroy_surface_and_join().await;
        self.output_slots.lock_unpoison().clear();
        self.capture_slots.lock_unpoison().clear();
    }
}

fn take_optional_fence(flags: u32, fds: &mut Vec<OwnedFd>) -> Option<OwnedFd> {
    if (flags & ENC_INPUT_FLAG_HAS_FENCE) != 0 && !fds.is_empty() {
        Some(fds.remove(0))
    } else {
        None
    }
}
