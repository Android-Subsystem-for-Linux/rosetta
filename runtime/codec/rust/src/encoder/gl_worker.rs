//! Dedicated per-encoder GLES3 + input worker thread (`asl-enc-gl-<id>`).
//!
//! Owns the instance's `EglBlitter`, `EGLSurface`, and input `ANativeWindow` so idle `CodecService`
//! consumes zero EGL VRAM and one stalled guest never stalls other containers. Enforces strict
//! teardown order: pause blits & drop `Arc<OwnedMediaCodec>` -> coordinator stops & deletes
//! `AMediaCodec` -> GL thread destroys `EGLSurface` & `EglBlitter` -> `ANativeWindow_release`.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::{Arc, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use asl_media::ahb_pool::{AhbPoolReceiver, AndroidAhbTransport};
use asl_media::egl_blitter::{AhbCacheKey, BlitTransform, ColorMatrix, EglBlitter};
use asl_media::sync_fence::merge_optional_fences;
use asl_ndk_compat::ahb::OwnedAhb;
use asl_ndk_compat::egl::EglSurface;
use asl_ndk_compat::window::set_buffers_data_space;
use log::warn;
use ndk_sys::{ANativeWindow, ANativeWindow_release};
use rustix::io::fcntl_dupfd_cloexec;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use crate::ahb_inbox::AhbFrameInbox;
use crate::encoder::cpu_blit::{
    CpuBlitTarget, CpuFrameLayout, RegisteredOutputSlot, blit_cpu_bytes, blit_transient_memfd,
};
use crate::encoder::format::{
    compute_monotonic_pts_ns, resolve_cpu_slice_range, resolve_local_frame_crop,
};
use crate::encoder::ndk_codec::OwnedMediaCodec;
use crate::protocol::ENC_INPUT_FLAG_FORCE_KEYFRAME;
use crate::server::CodecSignal;
use crate::store::LocalFrameStore;

const AHB_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

/// Source payload for one queued encoder input frame.
pub enum EncInputSource {
    LocalFrame {
        frame_handle: u32,
        extra_acquire_fence: Option<OwnedFd>,
    },
    AhbPool {
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        extra_acquire_fence: Option<OwnedFd>,
    },
    RegisteredMemfd {
        slot: Arc<RegisteredOutputSlot>,
        data_offset: u32,
        length: u32,
        layout: CpuFrameLayout,
    },
    TransientMemfd {
        fd: OwnedFd,
        data_offset: u32,
        length: u32,
        layout: CpuFrameLayout,
    },
}

/// One frame queued to the encoder's GL worker thread.
pub struct EncInputJob {
    pub buf_index: u32,
    pub flags: u32,
    pub pts_us: i64,
    pub source: EncInputSource,
}

pub enum GlWorkerCmd {
    BlitInput(EncInputJob),
    Drain(oneshot::Sender<Result<(), String>>),
    PauseForFlush(oneshot::Sender<()>),
    ResumeAfterFlush,
    EvictAhb(AhbCacheKey),
    PauseForCodecDelete(oneshot::Sender<()>),
    DestroySurface,
}

/// Wrapper passing a uniquely owned `ANativeWindow*` across thread boundaries.
pub struct SendWindow(pub NonNull<ANativeWindow>);

// SAFETY: Ownership of `ANativeWindow*` transfers exclusively to the GL worker thread, which
// creates its `EGLSurface`, destroys it, and calls `ANativeWindow_release` before exiting.
unsafe impl Send for SendWindow {}

impl SendWindow {
    /// Releases the owned `ANativeWindow*` via `ANativeWindow_release`.
    ///
    /// # Safety
    /// Any `AMediaCodec` or `EGLSurface` attached to this window must already be destroyed.
    pub unsafe fn release(self) {
        // SAFETY: Caller guarantees codec and `EGLSurface` have been torn down.
        unsafe { ANativeWindow_release(self.0.as_ptr()) };
    }
}

pub struct GlWorkerConfig {
    pub encoder_id: u64,
    pub width: u32,
    pub height: u32,
    pub color_matrix: ColorMatrix,
    pub dataspace: i32,
    pub codec: Arc<OwnedMediaCodec>,
    pub window: SendWindow,
    pub frame_store: Arc<LocalFrameStore>,
    pub ahb_receiver: Arc<AhbPoolReceiver<AndroidAhbTransport>>,
    pub ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
    pub signal_tx: mpsc::UnboundedSender<CodecSignal>,
}

/// Handle to a running per-encoder GL worker thread.
pub struct EncoderGlWorker {
    tx: mpsc::UnboundedSender<GlWorkerCmd>,
    join: AsyncMutex<Option<JoinHandle<()>>>,
}

impl EncoderGlWorker {
    pub fn spawn(cfg: GlWorkerConfig) -> Result<Self, (String, SendWindow)> {
        let (tx, rx) = mpsc::unbounded_channel::<GlWorkerCmd>();
        let (init_tx, init_rx) = std_mpsc::sync_channel::<Result<(), (String, SendWindow)>>(1);
        let raw_win = cfg.window.0;
        let thread_name = format!("asl-enc-gl-{}", cfg.encoder_id);

        let join = match thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_gl_worker_thread(cfg, rx, &init_tx))
        {
            Ok(h) => h,
            Err(e) => {
                return Err((
                    format!("spawn encoder GL worker failed: {e}"),
                    SendWindow(raw_win),
                ));
            }
        };

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                join: AsyncMutex::new(Some(join)),
            }),
            Ok(Err((err, win))) => {
                let _ = join.join();
                Err((err, win))
            }
            Err(_) => {
                let _ = join.join();
                Err((
                    "encoder GL worker exited during initialization".to_owned(),
                    SendWindow(raw_win),
                ))
            }
        }
    }

    pub fn send(&self, cmd: GlWorkerCmd) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| "encoder GL worker channel closed".to_owned())
    }

    pub async fn pause_for_codec_delete(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .tx
            .send(GlWorkerCmd::PauseForCodecDelete(ack_tx))
            .is_ok()
        {
            let _ = ack_rx.await;
        }
    }

    pub async fn destroy_surface_and_join(&self) {
        let _ = self.tx.send(GlWorkerCmd::DestroySurface);
        if let Some(handle) = self.join.lock().await.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
    }
}

struct GlWorkerCtx {
    encoder_id: u64,
    width: u32,
    height: u32,
    color_matrix: ColorMatrix,
    blitter: EglBlitter,
    surface: EglSurface,
    codec: Option<Arc<OwnedMediaCodec>>,
    frame_store: Arc<LocalFrameStore>,
    ahb_receiver: Arc<AhbPoolReceiver<AndroidAhbTransport>>,
    ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
    last_pts_ns: Option<i64>,
}

fn init_gl_worker(
    cfg: GlWorkerConfig,
    init_tx: &std_mpsc::SyncSender<Result<(), (String, SendWindow)>>,
) -> Option<(GlWorkerCtx, NonNull<ANativeWindow>)> {
    let window = cfg.window.0;
    let blitter = match EglBlitter::create() {
        Ok(b) => b,
        Err(err) => {
            // Return `SendWindow` to caller so `AMediaCodec` stops/deletes BEFORE `ANativeWindow_release`.
            drop(cfg.codec);
            let _ = init_tx.send(Err((err, SendWindow(window))));
            return None;
        }
    };
    // SAFETY: `window` is a live `ANativeWindow*` owned by this thread until `DestroySurface`.
    let surface = match unsafe { blitter.context().create_window_surface(window) } {
        Ok(s) => s,
        Err(err) => {
            drop(blitter);
            drop(cfg.codec);
            let _ = init_tx.send(Err((err, SendWindow(window))));
            return None;
        }
    };
    if cfg.dataspace != 0 {
        // SAFETY: `window` is live and attached to `surface`; applying explicit V0 `ADataSpace`
        // after `eglCreateWindowSurface` ensures `GraphicBufferSource` and vendor converters
        // receive standard/transfer/range bitfields rather than legacy `0x104` / `UNKNOWN`.
        if let Err(rc) = unsafe { set_buffers_data_space(window, cfg.dataspace) } {
            warn!(
                "encoder {}: ANativeWindow_setBuffersDataSpace({:#x}) failed (rc={rc})",
                cfg.encoder_id, cfg.dataspace
            );
        }
    }
    let _ = init_tx.send(Ok(()));

    let ctx = GlWorkerCtx {
        encoder_id: cfg.encoder_id,
        width: cfg.width,
        height: cfg.height,
        color_matrix: cfg.color_matrix,
        blitter,
        surface,
        codec: Some(cfg.codec),
        frame_store: cfg.frame_store,
        ahb_receiver: cfg.ahb_receiver,
        ahb_inbox: cfg.ahb_inbox,
        signal_tx: cfg.signal_tx,
        last_pts_ns: None,
    };
    Some((ctx, window))
}

fn run_gl_worker_thread(
    cfg: GlWorkerConfig,
    mut rx: mpsc::UnboundedReceiver<GlWorkerCmd>,
    init_tx: &std_mpsc::SyncSender<Result<(), (String, SendWindow)>>,
) {
    let Some((mut ctx, window)) = init_gl_worker(cfg, init_tx) else {
        return;
    };

    let mut deferred_inputs: VecDeque<EncInputJob> = VecDeque::new();
    while let Some(cmd) = rx.blocking_recv() {
        match cmd {
            GlWorkerCmd::BlitInput(job) => ctx.handle_input(job),
            GlWorkerCmd::Drain(ack) => {
                let res = ctx.codec.as_ref().map_or_else(
                    || Err("encoder already stopped".to_owned()),
                    |c| c.signal_end_of_input_stream(),
                );
                let _ = ack.send(res);
            }
            GlWorkerCmd::PauseForFlush(ack) => {
                ctx.last_pts_ns = None;
                ctx.blitter.clear();
                let _ = ack.send(());
                if !wait_for_resume_after_flush(&mut rx, &mut ctx, &mut deferred_inputs) {
                    break;
                }
                while let Some(job) = deferred_inputs.pop_front() {
                    ctx.handle_input(job);
                }
            }
            GlWorkerCmd::ResumeAfterFlush => {}
            GlWorkerCmd::EvictAhb(key) => ctx.blitter.evict(key),
            GlWorkerCmd::PauseForCodecDelete(ack) => {
                // Drop `Arc<OwnedMediaCodec>` so coordinator holds the sole reference and can run
                // `AMediaCodec_stop` + `AMediaCodec_delete` while `surface` and `window` stay live.
                ctx.codec.take();
                let _ = ack.send(());
                wait_for_destroy_surface(&mut rx);
                break;
            }
            GlWorkerCmd::DestroySurface => break,
        }
    }

    // Strict final teardown on the owning GL thread AFTER `AMediaCodec_stop` + `AMediaCodec_delete`.
    let _ = ctx.blitter.context().make_current_surfaceless();
    // SAFETY: `ctx.surface` belongs to `ctx.blitter.context().display()` and is never used again.
    unsafe { ctx.blitter.context().destroy_surface(ctx.surface) };
    drop(ctx.blitter);
    // SAFETY: `window` was acquired by `AMediaCodec_createInputSurface` and `EGLSurface` is gone.
    unsafe { ANativeWindow_release(window.as_ptr()) };
}

fn wait_for_resume_after_flush(
    rx: &mut mpsc::UnboundedReceiver<GlWorkerCmd>,
    ctx: &mut GlWorkerCtx,
    deferred_inputs: &mut VecDeque<EncInputJob>,
) -> bool {
    while let Some(cmd) = rx.blocking_recv() {
        match cmd {
            GlWorkerCmd::ResumeAfterFlush => return true,
            GlWorkerCmd::BlitInput(job) => deferred_inputs.push_back(job),
            GlWorkerCmd::EvictAhb(key) => ctx.blitter.evict(key),
            GlWorkerCmd::PauseForFlush(ack) => {
                ctx.last_pts_ns = None;
                let _ = ack.send(());
            }
            GlWorkerCmd::Drain(ack) => {
                let _ = ack.send(Err("encoder paused for flush".to_owned()));
            }
            GlWorkerCmd::PauseForCodecDelete(ack) => {
                ctx.codec.take();
                let _ = ack.send(());
                wait_for_destroy_surface(rx);
                return false;
            }
            GlWorkerCmd::DestroySurface => return false,
        }
    }
    false
}

fn wait_for_destroy_surface(rx: &mut mpsc::UnboundedReceiver<GlWorkerCmd>) {
    while let Some(cmd) = rx.blocking_recv() {
        if matches!(cmd, GlWorkerCmd::DestroySurface) {
            break;
        }
    }
}

impl GlWorkerCtx {
    fn handle_input(&mut self, job: EncInputJob) {
        if (job.flags & ENC_INPUT_FLAG_FORCE_KEYFRAME) != 0
            && let Some(ref codec) = self.codec
            && let Err(err) = codec.set_parameters(None, true, None)
        {
            warn!("encoder {}: request-sync failed: {err}", self.encoder_id);
        }
        let pts_ns = compute_monotonic_pts_ns(job.pts_us, &mut self.last_pts_ns);

        let (status, release_fence) = match job.source {
            EncInputSource::LocalFrame {
                frame_handle,
                extra_acquire_fence,
            } => (
                self.blit_local_frame(frame_handle, extra_acquire_fence, pts_ns),
                None,
            ),
            EncInputSource::AhbPool {
                peer_channel_id,
                pool_id,
                buf_id,
                generation,
                extra_acquire_fence,
            } => self.blit_ahb_pool(
                peer_channel_id,
                pool_id,
                buf_id,
                generation,
                extra_acquire_fence,
                pts_ns,
            ),
            EncInputSource::RegisteredMemfd {
                slot,
                data_offset,
                length,
                layout,
            } => {
                let status = match resolve_cpu_slice_range(slot.mmap.len(), data_offset, length) {
                    Ok(range) => {
                        let mut target = self.cpu_target();
                        blit_cpu_bytes(&mut target, &slot.mmap.as_slice()[range], layout, pts_ns)
                    }
                    Err(errno) => errno,
                };
                (status, None)
            }
            EncInputSource::TransientMemfd {
                fd,
                data_offset,
                length,
                layout,
            } => {
                let mut target = self.cpu_target();
                (
                    blit_transient_memfd(&mut target, &fd, data_offset, length, layout, pts_ns),
                    None,
                )
            }
        };

        let _ = self.signal_tx.send(CodecSignal::EncInputDone {
            buf_index: job.buf_index,
            status,
            release_fence,
        });
    }

    fn cpu_target(&mut self) -> CpuBlitTarget<'_> {
        CpuBlitTarget {
            encoder_id: self.encoder_id,
            blitter: &mut self.blitter,
            surface: self.surface,
            width: self.width,
            height: self.height,
            color_matrix: self.color_matrix,
        }
    }

    fn blit_local_frame(
        &mut self,
        frame_handle: u32,
        extra_fence: Option<OwnedFd>,
        pts_ns: i64,
    ) -> i32 {
        let Some(frame) = self.frame_store.get(frame_handle) else {
            warn!(
                "encoder {}: local frame {frame_handle:#x} not found",
                self.encoder_id
            );
            return -libc::ENOENT;
        };
        let ahb = frame.hardware_buffer();
        let acq = merge_optional_fences(
            frame.dup_acquire_fence(),
            extra_fence,
            FENCE_FALLBACK_TIMEOUT_MS,
        );
        let crop = resolve_local_frame_crop(
            frame.meta.crop,
            frame.meta.width,
            frame.meta.height,
            self.width,
            self.height,
        );
        let transform =
            BlitTransform::default().with_pixel_crop(crop, frame.meta.width, frame.meta.height);
        // SAFETY: `self.surface` is a live `EGLSurface` owned by this thread on `self.blitter`.
        match unsafe {
            self.blitter.blit_ahb_to_surface(
                self.surface,
                self.width as i32,
                self.height as i32,
                &ahb,
                acq,
                transform,
                Some(pts_ns),
            )
        } {
            Ok(rel_fence) => {
                if let Some(f) = rel_fence {
                    frame.record_release_fence(f);
                }
                0
            }
            Err(err) => {
                warn!("encoder {}: local AHB blit failed: {err}", self.encoder_id);
                -libc::EIO
            }
        }
    }

    fn blit_ahb_pool(
        &mut self,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        extra_fence: Option<OwnedFd>,
        pts_ns: i64,
    ) -> (i32, Option<OwnedFd>) {
        let rx_ref = &self.ahb_receiver;
        let Some(received) = self.ahb_inbox.take_timeout(
            peer_channel_id,
            pool_id,
            buf_id,
            generation,
            AHB_WAIT_TIMEOUT,
            || rx_ref.has_peer(peer_channel_id),
        ) else {
            warn!(
                "encoder {}: timed out waiting for AHB lease ({peer_channel_id}, {pool_id}, {buf_id}, gen={generation})",
                self.encoder_id
            );
            return (-libc::ETIMEDOUT, None);
        };

        let acq = merge_optional_fences(
            received.acquire_fence,
            extra_fence,
            FENCE_FALLBACK_TIMEOUT_MS,
        );
        let transform = BlitTransform::default().with_pixel_crop(
            received.crop,
            received.buffer_meta.width,
            received.buffer_meta.height,
        );
        // SAFETY: `self.surface` is a live `EGLSurface` owned by this thread on `self.blitter`.
        let blit_res = unsafe {
            self.blitter.blit_ahb_to_surface(
                self.surface,
                self.width as i32,
                self.height as i32,
                &received.handle,
                acq,
                transform,
                Some(pts_ns),
            )
        };

        match blit_res {
            Ok(rel_fence) => {
                let (peer_fence, sentry_fence) = split_fence_for_peer_and_sentry(rel_fence);
                let _ = self.ahb_receiver.release_lease(
                    peer_channel_id,
                    pool_id,
                    buf_id,
                    generation,
                    peer_fence,
                );
                (0, sentry_fence)
            }
            Err(err) => {
                warn!("encoder {}: AHB pool blit failed: {err}", self.encoder_id);
                let _ = self.ahb_receiver.release_lease(
                    peer_channel_id,
                    pool_id,
                    buf_id,
                    generation,
                    None,
                );
                (-libc::EIO, None)
            }
        }
    }
}

fn split_fence_for_peer_and_sentry(fence: Option<OwnedFd>) -> (Option<OwnedFd>, Option<OwnedFd>) {
    let Some(f) = fence else {
        return (None, None);
    };
    let dup = fcntl_dupfd_cloexec(&f, 0).ok();
    (Some(f), dup)
}
