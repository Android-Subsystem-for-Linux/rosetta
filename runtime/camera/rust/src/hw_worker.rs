//! Android `HW_AHB` zero-copy camera capture worker owning `MediaImageReader`, a 4-slot upright
//! `OwnedAhb` pool, and a per-stream dedicated GLES3 `EglBlitter` thread (alive only while the
//! hardware camera stream is running).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use asl_foundation::sync::{CondvarUnpoisonExt, lock_unpoison};
use asl_media::ahb_pool::{AhbPoolSender, AndroidAhbTransport, alloc_pool_id};
use asl_media::egl_blitter::{BlitRotation, BlitTransform, EglBlitter};
use asl_media::image_reader::{MediaImageReader, MediaImageReaderConfig, OwnedAImage};
use asl_ndk_compat::ahb::OwnedAhb;
use log::warn;
use ndk_sys::{AHardwareBuffer_Format, AHardwareBuffer_UsageFlags, AIMAGE_FORMATS};

use crate::hw_pool::{HW_POOL_SLOTS, HwFrameRef, HwTransformState, PassthroughFrame, UprightPool};

const AIMAGE_FORMAT_PRIVATE: i32 = AIMAGE_FORMATS::AIMAGE_FORMAT_PRIVATE.0 as i32;
const FORMAT_RGBA8888: u32 = AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0;
const USAGE_GPU_SAMPLED: u64 =
    AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0;
const USAGE_GPU_FB: u64 = AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER.0;
const USAGE_OVERLAY: u64 = AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY.0;

pub type OnHwFrameFn = Arc<dyn Fn(HwFrameRef<AndroidAhbTransport>, i64) + Send + Sync>;

/// Configuration for creating an [`AndroidHwStream`].
#[derive(Clone, Copy, Debug)]
pub struct HwStreamConfig {
    pub camera_index: u32,
    pub dst_width: u32,
    pub dst_height: u32,
    pub initial_rotation_deg: u32,
    pub initial_mirror_h: bool,
}

struct WakeSignal {
    pending: Mutex<bool>,
    cv: Condvar,
    stop: AtomicBool,
}

impl WakeSignal {
    fn new() -> Self {
        Self {
            pending: Mutex::new(false),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    fn notify_frame(&self) {
        *lock_unpoison(&self.pending) = true;
        self.cv.notify_one();
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        *lock_unpoison(&self.pending) = true;
        self.cv.notify_all();
    }

    fn wait_next(&self) -> bool {
        let mut pending = lock_unpoison(&self.pending);
        while !*pending && !self.stop.load(Ordering::Acquire) {
            pending = self.cv.wait_unpoison(pending);
        }
        *pending = false;
        !self.stop.load(Ordering::Acquire)
    }
}

/// Active Android `HW_AHB` pipeline for one physical camera.
pub struct AndroidHwStream {
    window_ptr: u64,
    wake: Arc<WakeSignal>,
    transform: Arc<HwTransformState>,
    pool_id: u64,
    passthrough_pool_id: u64,
    registered_passthrough_ids: Arc<Mutex<HashSet<u64>>>,
    upright_pool: Arc<UprightPool<AndroidAhbTransport>>,
    ahb_sender: Arc<AhbPoolSender<AndroidAhbTransport>>,
    // Dropped only after `worker` finishes and Kotlin completes `StopStream` (unbindAll).
    _reader: Arc<MediaImageReader>,
    worker: Option<JoinHandle<()>>,
}

impl AndroidHwStream {
    pub fn start(
        cfg: HwStreamConfig,
        ahb_sender: Arc<AhbPoolSender<AndroidAhbTransport>>,
        on_frame: OnHwFrameFn,
    ) -> Result<Self, String> {
        let wake = Arc::new(WakeSignal::new());
        let wake_cb = Arc::clone(&wake);
        let reader_cfg = MediaImageReaderConfig {
            width: cfg.dst_width as i32,
            height: cfg.dst_height as i32,
            format: AIMAGE_FORMAT_PRIVATE,
            usage: USAGE_GPU_SAMPLED | USAGE_OVERLAY,
            max_images: HW_POOL_SLOTS as i32,
        };
        let reader = Arc::new(
            MediaImageReader::new(reader_cfg, {
                let wake_cb = Arc::clone(&wake_cb);
                move || wake_cb.notify_frame()
            })
            .or_else(|_| {
                MediaImageReader::new(
                    MediaImageReaderConfig {
                        usage: USAGE_GPU_SAMPLED,
                        ..reader_cfg
                    },
                    move || wake_cb.notify_frame(),
                )
            })?,
        );
        let window_ptr = reader.window()?.as_ptr() as usize as u64;

        let pool_id = alloc_pool_id();
        let passthrough_pool_id = alloc_pool_id();
        let (dst_w, dst_h) = (cfg.dst_width, cfg.dst_height);
        let upright_pool = UprightPool::new(pool_id, HW_POOL_SLOTS, dst_w, dst_h, move |idx| {
            allocate_upright_ahb(idx, dst_w, dst_h)
        });
        let transform = Arc::new(HwTransformState::new(
            cfg.initial_rotation_deg,
            cfg.initial_mirror_h,
        ));
        let registered_passthrough_ids = Arc::new(Mutex::new(HashSet::new()));

        let worker_cfg = WorkerContext {
            camera_index: cfg.camera_index,
            dst_width: cfg.dst_width,
            dst_height: cfg.dst_height,
            passthrough_pool_id,
            reader: Arc::clone(&reader),
            wake: Arc::clone(&wake),
            transform: Arc::clone(&transform),
            upright_pool: Arc::clone(&upright_pool),
            registered_passthrough_ids: Arc::clone(&registered_passthrough_ids),
            on_frame,
        };
        let worker = thread::Builder::new()
            .name(format!("asl-cam-gl-{}", cfg.camera_index))
            .spawn(move || run_gl_worker(&worker_cfg))
            .map_err(|e| format!("spawn asl-cam-gl-{}: {e}", cfg.camera_index))?;

        Ok(Self {
            window_ptr,
            wake,
            transform,
            pool_id,
            passthrough_pool_id,
            registered_passthrough_ids,
            upright_pool,
            ahb_sender,
            _reader: reader,
            worker: Some(worker),
        })
    }

    pub fn window_ptr(&self) -> u64 {
        self.window_ptr
    }

    pub fn update_transform(&self, rotation_deg: u32, mirror_h: bool) {
        self.transform.store(rotation_deg, mirror_h);
    }
}

impl Drop for AndroidHwStream {
    fn drop(&mut self) {
        self.wake.signal_stop();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        for buf_id in self.upright_pool.slot_buf_ids() {
            self.ahb_sender.unregister_buffer(self.pool_id, buf_id);
        }
        let passthrough_ids: Vec<u64> = lock_unpoison(&self.registered_passthrough_ids)
            .drain()
            .collect();
        for buf_id in passthrough_ids {
            self.ahb_sender
                .unregister_buffer(self.passthrough_pool_id, buf_id);
        }
    }
}

fn allocate_upright_ahb(idx: usize, width: u32, height: u32) -> Result<OwnedAhb, String> {
    let base_usage = USAGE_GPU_SAMPLED | USAGE_GPU_FB;
    let overlay_usage = base_usage | USAGE_OVERLAY;
    OwnedAhb::allocate(width, height, FORMAT_RGBA8888, overlay_usage)
        .or_else(|_| OwnedAhb::allocate(width, height, FORMAT_RGBA8888, base_usage))
        .map_err(|e| format!("AHardwareBuffer_allocate upright slot {idx} ({width}x{height}): {e}"))
}

struct WorkerContext {
    camera_index: u32,
    dst_width: u32,
    dst_height: u32,
    passthrough_pool_id: u64,
    reader: Arc<MediaImageReader>,
    wake: Arc<WakeSignal>,
    transform: Arc<HwTransformState>,
    upright_pool: Arc<UprightPool<AndroidAhbTransport>>,
    registered_passthrough_ids: Arc<Mutex<HashSet<u64>>>,
    on_frame: OnHwFrameFn,
}

fn run_gl_worker(ctx: &WorkerContext) {
    let mut blitter: Option<EglBlitter> = None;
    let passthrough_gen = AtomicU64::new(1);

    while ctx.wake.wait_next() {
        let image = match ctx.reader.acquire_latest_image() {
            Ok(Some(img)) => img,
            Ok(None) => continue,
            Err(err) => {
                warn!(
                    "camera {} acquire_latest_image failed: {err}",
                    ctx.camera_index
                );
                continue;
            }
        };
        process_camera_image(ctx, image, &mut blitter, &passthrough_gen);
    }

    // Drain any queued BufferQueue frames and drop `EglBlitter` on the GL thread that created it.
    let _ = ctx.reader.drain_stale_images();
    drop(blitter);
}

fn process_camera_image(
    ctx: &WorkerContext,
    image: OwnedAImage,
    blitter: &mut Option<EglBlitter>,
    passthrough_gen: &AtomicU64,
) {
    let Ok(img_w) = image
        .width()
        .and_then(|w| u32::try_from(w).map_err(|e| e.to_string()))
    else {
        return;
    };
    let Ok(img_h) = image
        .height()
        .and_then(|h| u32::try_from(h).map_err(|e| e.to_string()))
    else {
        return;
    };
    let ts_ns = image.timestamp_ns().unwrap_or(0);
    let (rot_deg, mirror_h) = ctx.transform.load();

    if rot_deg == 0 && !mirror_h && img_w == ctx.dst_width && img_h == ctx.dst_height {
        dispatch_passthrough(ctx, image, img_w, img_h, ts_ns, passthrough_gen);
        return;
    }
    blit_into_upright_slot(ctx, image, img_w, img_h, rot_deg, mirror_h, ts_ns, blitter);
}

fn dispatch_passthrough(
    ctx: &WorkerContext,
    mut image: OwnedAImage,
    img_w: u32,
    img_h: u32,
    ts_ns: i64,
    passthrough_gen: &AtomicU64,
) {
    let Ok(ahb) = image.hardware_buffer() else {
        return;
    };
    let buf_id = ahb.id().unwrap_or(ahb.as_ptr() as usize as u64);
    lock_unpoison(&ctx.registered_passthrough_ids).insert(buf_id);
    let acquire_fence = image.take_acquire_fence();
    let kept_image = Arc::new(Mutex::new(image));
    let pt = PassthroughFrame::new(ahb, acquire_fence, move |fence| {
        lock_unpoison(&kept_image).record_release_fence(fence);
    });
    let frame_gen = passthrough_gen.fetch_add(1, Ordering::Relaxed);
    let frame_ref =
        HwFrameRef::from_passthrough(ctx.passthrough_pool_id, buf_id, frame_gen, img_w, img_h, pt);
    (ctx.on_frame)(frame_ref, ts_ns);
}

#[allow(
    clippy::too_many_arguments,
    reason = "explicit camera geometry, orientation transform, timestamp, and GL blitter state"
)]
fn blit_into_upright_slot(
    ctx: &WorkerContext,
    mut image: OwnedAImage,
    img_w: u32,
    img_h: u32,
    rot_deg: u32,
    mirror_h: bool,
    ts_ns: i64,
    blitter: &mut Option<EglBlitter>,
) {
    let ticket = match ctx.upright_pool.try_acquire_write_slot() {
        Ok(Some(ticket)) => ticket,
        Ok(None) => {
            // All upright slots are pinned by clients/consumers; return camera image immediately.
            let acq = image.take_acquire_fence();
            image.delete_async(acq);
            return;
        }
        Err(err) => {
            warn!("camera {} {err}", ctx.camera_index);
            let acq = image.take_acquire_fence();
            image.delete_async(acq);
            return;
        }
    };
    let Ok(src_ahb) = image.hardware_buffer() else {
        ctx.upright_pool
            .abort_write_slot(ticket.slot_idx, ticket.last_release_fence);
        return;
    };
    let active_blitter = match blitter {
        Some(b) => b,
        None => match EglBlitter::create() {
            Ok(created) => blitter.insert(created),
            Err(err) => {
                warn!(
                    "camera {} EglBlitter::create failed: {err}",
                    ctx.camera_index
                );
                ctx.upright_pool
                    .abort_write_slot(ticket.slot_idx, ticket.last_release_fence);
                return;
            }
        },
    };

    let rotation = BlitRotation::from_degrees(rot_deg).unwrap_or(BlitRotation::Rotate0);
    let (rot_w, rot_h) = match rotation {
        BlitRotation::Rotate90 | BlitRotation::Rotate270 => (img_h, img_w),
        BlitRotation::Rotate0 | BlitRotation::Rotate180 => (img_w, img_h),
    };
    let transform = BlitTransform {
        rotation,
        mirror_horizontal: mirror_h,
        flip_y: false,
        ..Default::default()
    }
    .with_aspect_center_crop(rot_w, rot_h, ctx.dst_width, ctx.dst_height);

    let src_acq = image.take_acquire_fence();
    match active_blitter.blit_ahb_to_ahb(
        &src_ahb,
        src_acq,
        &ticket.handle,
        ticket.last_release_fence,
        ctx.dst_width as i32,
        ctx.dst_height as i32,
        transform,
    ) {
        Ok(fences) => {
            if let Some(src_rel) = fences.src_release_fence {
                image.record_release_fence(src_rel);
            }
            drop(image);
            let frame_ref = ctx
                .upright_pool
                .commit_write_slot(ticket.slot_idx, fences.dst_acquire_fence);
            (ctx.on_frame)(frame_ref, ts_ns);
        }
        Err(err) => {
            warn!("camera {} blit_ahb_to_ahb failed: {err}", ctx.camera_index);
            ctx.upright_pool.abort_write_slot(ticket.slot_idx, None);
        }
    }
}
