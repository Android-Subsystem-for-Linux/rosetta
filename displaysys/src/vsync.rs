//! VSYNC-paced scene presenter powered by Android NDK ALooper + AChoreographer (API 26+).
//! Serializes ANativeWindow attach/detach with frame commits and causes zero idle wakeups
//! when no frame is pending.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use log::{error, warn};

use crate::bridge::{
    self, ROSETTA_COMPOSE_DEVICE, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer,
};
use crate::proto::DRM_FORMAT_ABGR8888;
use crate::viewport::{DisplayViewport, LayerGeometry, transform_layer};

pub struct PendingScene {
    pub frame_seq: u64,
    pub layers: Vec<RosettaComposeLayer>,
}

type FrameDoneFn = Arc<dyn Fn(u64, u64) + Send + Sync>;

struct SurfaceState {
    window: Option<NonNull<c_void>>,
    width: i32,
    height: i32,
    target_cb: u32,
    target_w: i32,
    target_h: i32,
    viewport: DisplayViewport,
    last_scene: Option<Vec<RosettaComposeLayer>>,
    zoomed_scratch: Vec<RosettaComposeLayer>,
}

// SAFETY: `ANativeWindow*` is a thread-safe reference-counted NDK handle serialized under `Mutex`.
unsafe impl Send for SurfaceState {}

struct SharedState {
    surface: Mutex<SurfaceState>,
    pending: Mutex<Option<PendingScene>>,
    viewport_dirty: AtomicBool,
    choreographer_scheduled: AtomicBool,
    stop: AtomicBool,
    on_frame_done: FrameDoneFn,
}

struct LooperPtr(NonNull<ndk_sys::ALooper>);
// SAFETY: `ALooper_wake` and `ALooper_release` are explicitly thread-safe in the Android NDK.
unsafe impl Send for LooperPtr {}
unsafe impl Sync for LooperPtr {}

pub struct VsyncPresenter {
    shared: Arc<SharedState>,
    looper: LooperPtr,
    thread: Option<JoinHandle<()>>,
}

impl VsyncPresenter {
    pub fn start(on_frame_done: FrameDoneFn) -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            surface: Mutex::new(SurfaceState {
                window: None,
                width: 0,
                height: 0,
                target_cb: 0,
                target_w: 0,
                target_h: 0,
                viewport: DisplayViewport::default(),
                last_scene: None,
                zoomed_scratch: Vec::new(),
            }),
            pending: Mutex::new(None),
            viewport_dirty: AtomicBool::new(false),
            choreographer_scheduled: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            on_frame_done,
        });

        let (tx, rx) = mpsc::sync_channel::<Result<LooperPtr, String>>(1);
        let loop_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("rosetta-vsync".into())
            .spawn(move || vsync_thread_main(loop_shared, tx))
            .map_err(|e| format!("spawn vsync thread: {e}"))?;

        let looper = rx
            .recv()
            .map_err(|_| "vsync thread exited before ALooper initialization".to_string())??;

        Ok(Self {
            shared,
            looper,
            thread: Some(thread),
        })
    }

    /// Takes ownership of one `ANativeWindow` reference (from `ANativeWindow_fromSurface`) and
    /// attaches it synchronously to gfxstream's FrameBuffer.
    ///
    /// # Safety
    /// `native_window` must be a valid non-null `ANativeWindow*` with an owned reference.
    pub unsafe fn attach_window(
        &self,
        native_window: *mut c_void,
        width: i32,
        height: i32,
    ) -> Result<(), String> {
        let Some(new_win) = NonNull::new(native_window) else {
            return Err("attach_window called with null ANativeWindow".into());
        };
        let mut guard = self
            .shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: `new_win` is a live owned `ANativeWindow*`.
        let attach_res = unsafe { bridge::attach_window(new_win.as_ptr(), width, height) };
        if let Err(err) = attach_res {
            // SAFETY: Releasing the owned reference passed by caller on failure.
            unsafe { ndk_sys::ANativeWindow_release(new_win.as_ptr().cast()) };
            return Err(err);
        }
        if let Some(prev) = guard.window.replace(new_win) {
            // SAFETY: gfxstream already detached `prev` during setupSubWindow(deleteExisting=true).
            unsafe { ndk_sys::ANativeWindow_release(prev.as_ptr().cast()) };
        }
        if guard.width != width || guard.height != height {
            guard.viewport = DisplayViewport::default();
            guard.last_scene = None;
        }
        guard.width = width;
        guard.height = height;
        Ok(())
    }

    /// Synchronously detaches any attached `ANativeWindow` before `surfaceDestroyed` returns.
    pub fn detach_window(&self) {
        let mut guard = self
            .shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.last_scene = None;
        self.shared.viewport_dirty.store(false, Ordering::Release);
        if let Some(prev) = guard.window.take() {
            if let Err(err) = bridge::detach_window() {
                warn!("detach_window bridge error: {err}");
            }
            // SAFETY: gfxstream synchronously unbound and released its ref inside detach_window.
            unsafe { ndk_sys::ANativeWindow_release(prev.as_ptr().cast()) };
        }
        // Complete any queued scene immediately so the guest compositor never stalls while hidden.
        if let Some(pending) = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            (self.shared.on_frame_done)(pending.frame_seq, monotonic_time_ns());
        }
    }

    pub fn set_viewport(&self, zoom: f32, pan_x: f32, pan_y: f32) {
        let next = DisplayViewport::clamped(zoom, pan_x, pan_y);
        let should_repaint = {
            let mut guard = self
                .shared
                .surface
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.viewport == next {
                return;
            }
            guard.viewport = next;
            guard.window.is_some() && guard.last_scene.is_some()
        };
        if should_repaint {
            self.shared.viewport_dirty.store(true, Ordering::Release);
            // SAFETY: `self.looper.0` is an acquired ALooper kept alive until `stop()` joins the thread.
            unsafe { ndk_sys::ALooper_wake(self.looper.0.as_ptr()) };
        }
    }

    pub fn invalidate_cb(&self, cb_handle: u32) {
        let mut guard = self
            .shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard
            .last_scene
            .as_ref()
            .is_some_and(|layers| layers.iter().any(|l| l.cb_handle == cb_handle))
        {
            guard.last_scene = None;
        }
    }

    pub fn clear_cached_scene(&self) {
        self.shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_scene = None;
    }

    pub fn is_attached(&self) -> bool {
        self.shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window
            .is_some()
    }

    pub fn submit_scene(&self, scene: PendingScene) {
        if !self.is_attached() {
            (self.shared.on_frame_done)(scene.frame_seq, monotonic_time_ns());
            return;
        }
        let superseded = {
            let mut guard = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.replace(scene)
        };
        if let Some(old) = superseded {
            (self.shared.on_frame_done)(old.frame_seq, monotonic_time_ns());
        }
        // SAFETY: `self.looper.0` is an acquired ALooper kept alive until `stop()` joins the thread.
        unsafe { ndk_sys::ALooper_wake(self.looper.0.as_ptr()) };
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // SAFETY: `ALooper_wake` is thread-safe and valid while `self.looper` holds its ref.
        unsafe { ndk_sys::ALooper_wake(self.looper.0.as_ptr()) };
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.detach_window();
        let mut guard = self
            .shared
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.target_cb != 0 {
            bridge::destroy_2d_buffer(guard.target_cb);
            guard.target_cb = 0;
            guard.target_w = 0;
            guard.target_h = 0;
        }
    }
}

impl Drop for VsyncPresenter {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: Matching `ALooper_acquire` from `vsync_thread_main`; thread already joined.
        unsafe { ndk_sys::ALooper_release(self.looper.0.as_ptr()) };
    }
}

fn vsync_thread_main(shared: Arc<SharedState>, ready: mpsc::SyncSender<Result<LooperPtr, String>>) {
    // SAFETY: Preparing this dedicated thread's ALooper for AChoreographer callbacks.
    let looper = unsafe {
        ndk_sys::ALooper_prepare(ndk_sys::ALOOPER_PREPARE_ALLOW_NON_CALLBACKS as libc::c_int)
    };
    let Some(looper_nn) = NonNull::new(looper) else {
        let _ = ready.send(Err("ALooper_prepare returned null".into()));
        return;
    };
    // SAFETY: Acquiring a ref for `VsyncPresenter` to call `ALooper_wake` safely from other threads.
    unsafe { ndk_sys::ALooper_acquire(looper_nn.as_ptr()) };

    // SAFETY: Thread has a prepared ALooper, so `AChoreographer_getInstance` returns its instance.
    let choreographer = unsafe { ndk_sys::AChoreographer_getInstance() };
    if choreographer.is_null() {
        // SAFETY: Release the extra ref before exiting on init failure.
        unsafe { ndk_sys::ALooper_release(looper_nn.as_ptr()) };
        let _ = ready.send(Err("AChoreographer_getInstance returned null".into()));
        return;
    }

    if ready.send(Ok(LooperPtr(looper_nn))).is_err() {
        return;
    }

    let raw_shared = Arc::as_ptr(&shared) as *mut c_void;
    while !shared.stop.load(Ordering::Acquire) {
        let has_work = shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
            || shared.viewport_dirty.load(Ordering::Acquire);
        if has_work && !shared.choreographer_scheduled.swap(true, Ordering::AcqRel) {
            // SAFETY: `choreographer` belongs to this thread's ALooper and `shared` lives
            // until after this thread exits and is joined in `VsyncPresenter::stop`.
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback(
                    choreographer,
                    Some(choreographer_frame_callback),
                    raw_shared,
                );
            }
        }
        // SAFETY: Polling this thread's prepared ALooper until woken or VSYNC fires.
        unsafe {
            ndk_sys::ALooper_pollOnce(
                -1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
}

unsafe extern "C" fn choreographer_frame_callback(
    frame_time_nanos: libc::c_long,
    data: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` was passed as `Arc::as_ptr(&shared)` from `vsync_thread_main`, which stays
    // alive until after this ALooper thread exits.
    let shared = unsafe { &*(data as *const SharedState) };
    shared
        .choreographer_scheduled
        .store(false, Ordering::Release);
    if shared.stop.load(Ordering::Acquire) {
        return;
    }

    let pending_scene = shared
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(scene) = pending_scene {
        shared.viewport_dirty.store(false, Ordering::Release);
        {
            let mut surface = shared.surface.lock().unwrap_or_else(|e| e.into_inner());
            present_with_viewport(&mut surface, &scene.layers, scene.frame_seq);
            surface.last_scene = Some(scene.layers);
        }
        let ts = if frame_time_nanos > 0 {
            frame_time_nanos as u64
        } else {
            monotonic_time_ns()
        };
        (shared.on_frame_done)(scene.frame_seq, ts);
        return;
    }

    if shared.viewport_dirty.swap(false, Ordering::AcqRel) {
        let mut surface = shared.surface.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(layers) = surface.last_scene.take() {
            present_with_viewport(&mut surface, &layers, 0);
            surface.last_scene = Some(layers);
        }
    }
}

fn present_with_viewport(surface: &mut SurfaceState, layers: &[RosettaComposeLayer], seq: u64) {
    if surface.window.is_none() || surface.width <= 0 || surface.height <= 0 {
        return;
    }
    let viewport = surface.viewport;
    if !viewport.is_zoomed() {
        let needs_target =
            layers.len() != 1 || (layers[0].flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT) == 0;
        if needs_target {
            ensure_target_cb(surface);
        }
        if let Err(err) =
            bridge::present_scene(surface.target_cb, layers, surface.width, surface.height)
        {
            error!("present_scene(seq={seq}) failed: {err}");
        }
        return;
    }

    ensure_target_cb(surface);
    surface.zoomed_scratch.clear();
    for layer in layers {
        let geom = LayerGeometry {
            dst_left: layer.dst_left,
            dst_top: layer.dst_top,
            dst_right: layer.dst_right,
            dst_bottom: layer.dst_bottom,
            src_left: layer.src_left,
            src_top: layer.src_top,
            src_right: layer.src_right,
            src_bottom: layer.src_bottom,
            is_textured: layer.compose_mode == ROSETTA_COMPOSE_DEVICE,
        };
        if let Some(mapped) = transform_layer(geom, surface.width, surface.height, viewport) {
            let mut next = *layer;
            next.dst_left = mapped.dst_left;
            next.dst_top = mapped.dst_top;
            next.dst_right = mapped.dst_right;
            next.dst_bottom = mapped.dst_bottom;
            next.src_left = mapped.src_left;
            next.src_top = mapped.src_top;
            next.src_right = mapped.src_right;
            next.src_bottom = mapped.src_bottom;
            next.flags &= !ROSETTA_LAYER_FLAG_DIRECT_SCANOUT;
            surface.zoomed_scratch.push(next);
        }
    }
    if let Err(err) = bridge::present_scene(
        surface.target_cb,
        &surface.zoomed_scratch,
        surface.width,
        surface.height,
    ) {
        error!(
            "present_scene(seq={seq}, zoom={}) failed: {err}",
            viewport.zoom
        );
    }
}

fn ensure_target_cb(surface: &mut SurfaceState) {
    if surface.target_cb != 0
        && surface.target_w == surface.width
        && surface.target_h == surface.height
    {
        return;
    }
    if surface.target_cb != 0 {
        bridge::destroy_2d_buffer(surface.target_cb);
        surface.target_cb = 0;
    }
    match bridge::create_2d_buffer(surface.width, surface.height, DRM_FORMAT_ABGR8888) {
        Some(handle) => {
            surface.target_cb = handle;
            surface.target_w = surface.width;
            surface.target_h = surface.height;
        }
        None => {
            error!(
                "failed to create composition target ColorBuffer ({}x{})",
                surface.width, surface.height
            );
            surface.target_w = 0;
            surface.target_h = 0;
        }
    }
}

fn monotonic_time_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid stack `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
