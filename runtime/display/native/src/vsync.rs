//! VSYNC-paced scene presenter powered by Android NDK `ALooper` + `AChoreographer`.
//!
//! All `FramePresenter` operations (`attach`, `detach`, `present`, `evict_handles`) execute
//! exclusively on the dedicated `rosetta-vsync` thread so native EGL contexts never migrate
//! threads, `ANativeWindow` lifecycle never touches AEMU `FrameBuffer` locks, and idle scenes
//! cause zero VSYNC wakeups.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use log::error;
use tokio::sync::oneshot;

use crate::bridge::{
    FrameResult, ROSETTA_COMPOSE_DEVICE, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer,
};
use crate::presenter::ahb_2d::Native2dStore;
use crate::presenter::{
    FramePresenter, FrameResultFn, PresentOutcome, PresenterTier, create_presenter,
};
use crate::viewport::{DisplayViewport, LayerGeometry, transform_layer};

pub struct PendingScene {
    pub frame_seq: u64,
    pub layers: Vec<RosettaComposeLayer>,
}

type RedrawFn = Arc<dyn Fn() + Send + Sync>;

enum ControlCmd {
    Attach {
        window: SendWindowPtr,
        width: i32,
        height: i32,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Detach {
        reply: oneshot::Sender<()>,
    },
    SetViewport {
        viewport: DisplayViewport,
    },
    Stop {
        reply: oneshot::Sender<()>,
    },
}

struct SendWindowPtr(NonNull<c_void>);
// SAFETY: `ANativeWindow*` is an NDK thread-safe reference-counted handle; ownership of one
// acquired reference transfers strictly across the command channel to the VSYNC thread.
unsafe impl Send for SendWindowPtr {}

struct SharedState {
    commands: Mutex<VecDeque<ControlCmd>>,
    pending: Mutex<Option<PendingScene>>,
    evictions: Mutex<Vec<u32>>,
    attached: AtomicBool,
    choreographer_scheduled: AtomicBool,
    stop: AtomicBool,
    on_frame_result: FrameResultFn,
    on_redraw_needed: RedrawFn,
}

struct LooperPtr(NonNull<ndk_sys::ALooper>);
// SAFETY: `ALooper_wake` and `ALooper_release` are explicitly thread-safe in the Android NDK.
unsafe impl Send for LooperPtr {}
unsafe impl Sync for LooperPtr {}

struct ThreadState {
    shared: Arc<SharedState>,
    presenter: Box<dyn FramePresenter>,
    window: Option<NonNull<c_void>>,
    width: i32,
    height: i32,
    viewport: DisplayViewport,
}

pub struct VsyncPresenter {
    shared: Arc<SharedState>,
    looper: LooperPtr,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl VsyncPresenter {
    pub fn start(
        ahb_2d: Arc<Native2dStore>,
        on_frame_result: FrameResultFn,
        on_redraw_needed: RedrawFn,
    ) -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            commands: Mutex::new(VecDeque::new()),
            pending: Mutex::new(None),
            evictions: Mutex::new(Vec::new()),
            attached: AtomicBool::new(false),
            choreographer_scheduled: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            on_frame_result,
            on_redraw_needed,
        });

        let (tx, rx) = mpsc::sync_channel::<Result<LooperPtr, String>>(1);
        let loop_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("rosetta-vsync".into())
            .spawn(move || vsync_thread_main(loop_shared, ahb_2d, tx))
            .map_err(|e| format!("spawn vsync thread: {e}"))?;

        let looper = rx
            .recv()
            .map_err(|_| "vsync thread exited before initialization".to_string())??;

        Ok(Self {
            shared,
            looper,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Takes ownership of one `ANativeWindow` reference (from `ANativeWindow_fromSurface`) and
    /// attaches it asynchronously on the `rosetta-vsync` thread without blocking the caller.
    ///
    /// # Safety
    /// `native_window` must be a valid non-null `ANativeWindow*` with an owned reference.
    pub unsafe fn attach_window_async(
        &self,
        native_window: *mut c_void,
        width: i32,
        height: i32,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send + '_ {
        let window = NonNull::new(native_window).map(SendWindowPtr);
        async move {
            let Some(window) = window else {
                return Err("attach_window called with null ANativeWindow".into());
            };
            let (reply_tx, reply_rx) = oneshot::channel();
            self.push_command(ControlCmd::Attach {
                window,
                width,
                height,
                reply: reply_tx,
            });
            let res = reply_rx
                .await
                .map_err(|_| "vsync thread terminated during attach_window".to_string())?;
            if res.is_ok() {
                (self.shared.on_redraw_needed)();
            }
            res
        }
    }

    /// Asynchronously detaches any attached `ANativeWindow` on the `rosetta-vsync` thread.
    pub async fn detach_window_async(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.push_command(ControlCmd::Detach { reply: reply_tx });
        let _ = reply_rx.await;
        if let Some(pending) = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            (self.shared.on_frame_result)(FrameResult::Discarded {
                seq: pending.frame_seq,
            });
        }
    }

    pub fn set_viewport(&self, zoom: f32, pan_x: f32, pan_y: f32) {
        let viewport = DisplayViewport::clamped(zoom, pan_x, pan_y);
        self.push_command(ControlCmd::SetViewport { viewport });
    }

    pub fn evict_handle(&self, cb_handle: u32) {
        if cb_handle == 0 {
            return;
        }
        self.shared
            .evictions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cb_handle);
    }

    pub fn is_attached(&self) -> bool {
        self.shared.attached.load(Ordering::Acquire)
    }

    pub fn submit_scene(&self, mut scene: PendingScene) {
        if !self.is_attached() {
            (self.shared.on_frame_result)(FrameResult::Discarded {
                seq: scene.frame_seq,
            });
            return;
        }
        let superseded = {
            let mut guard = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                // Coalesced frames drop earlier partial damage; present full layers so HWC stays exact.
                for layer in &mut scene.layers {
                    layer.damage_rect = None;
                }
            }
            guard.replace(scene)
        };
        if let Some(old) = superseded {
            (self.shared.on_frame_result)(FrameResult::Discarded { seq: old.frame_seq });
        }
        self.wake_looper();
    }

    pub fn stop(&self) {
        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.push_command(ControlCmd::Stop { reply: reply_tx });
            let _ = reply_rx.blocking_recv();
            self.shared.stop.store(true, Ordering::Release);
            self.wake_looper();
            let _ = handle.join();
        }
    }

    fn push_command(&self, cmd: ControlCmd) {
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(cmd);
        self.wake_looper();
    }

    fn wake_looper(&self) {
        // SAFETY: `self.looper.0` is an acquired ALooper kept alive until `Drop`.
        unsafe { ndk_sys::ALooper_wake(self.looper.0.as_ptr()) };
    }
}

impl Drop for VsyncPresenter {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: Matching `ALooper_acquire` from `vsync_thread_main`; thread already joined.
        unsafe { ndk_sys::ALooper_release(self.looper.0.as_ptr()) };
    }
}

fn vsync_thread_main(
    shared: Arc<SharedState>,
    ahb_2d: Arc<Native2dStore>,
    ready: mpsc::SyncSender<Result<LooperPtr, String>>,
) {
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

    let presenter = match create_presenter(Arc::clone(&ahb_2d)) {
        Ok(p) => p,
        Err(err) => {
            // SAFETY: Release the extra ref before exiting on init failure.
            unsafe { ndk_sys::ALooper_release(looper_nn.as_ptr()) };
            let _ = ready.send(Err(format!("create display presenter failed: {err}")));
            return;
        }
    };
    ahb_2d.set_allow_gpu_swizzle(presenter.tier() == PresenterTier::NativeEgl);

    if ready.send(Ok(LooperPtr(looper_nn))).is_err() {
        return;
    }

    let mut state = Box::new(ThreadState {
        shared: Arc::clone(&shared),
        presenter,
        window: None,
        width: 0,
        height: 0,
        viewport: DisplayViewport::default(),
    });
    let state_ptr = (&mut *state as *mut ThreadState).cast::<c_void>();

    while !shared.stop.load(Ordering::Acquire) {
        if process_control_commands(&mut state) {
            break;
        }
        drain_evictions(&mut state);

        let has_work = shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if has_work && !shared.choreographer_scheduled.swap(true, Ordering::AcqRel) {
            // SAFETY: `choreographer` belongs to this thread's ALooper and `state` lives
            // until after this thread exits (no further `ALooper_pollOnce` runs after break).
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback(
                    choreographer,
                    Some(choreographer_frame_callback),
                    state_ptr,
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

    detach_state(&mut state);
}

fn process_control_commands(state: &mut ThreadState) -> bool {
    let mut should_stop = false;
    loop {
        let cmd = state
            .shared
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let Some(cmd) = cmd else {
            break;
        };
        match cmd {
            ControlCmd::Attach {
                window,
                width,
                height,
                reply,
            } => {
                let res = attach_state(state, window.0, width, height);
                let _ = reply.send(res);
            }
            ControlCmd::Detach { reply } => {
                detach_state(state);
                let _ = reply.send(());
            }
            ControlCmd::SetViewport { viewport } => {
                if state.viewport != viewport {
                    state.viewport = viewport;
                    if state.window.is_some() {
                        (state.shared.on_redraw_needed)();
                    }
                }
            }
            ControlCmd::Stop { reply } => {
                detach_state(state);
                state.shared.stop.store(true, Ordering::Release);
                let _ = reply.send(());
                should_stop = true;
            }
        }
    }
    should_stop
}

fn attach_state(
    state: &mut ThreadState,
    new_win: NonNull<c_void>,
    width: i32,
    height: i32,
) -> Result<(), String> {
    if width <= 0 || height <= 0 {
        // SAFETY: Releasing caller-owned ANativeWindow ref on invalid dimensions.
        unsafe { ndk_sys::ANativeWindow_release(new_win.as_ptr().cast()) };
        return Err(format!("attach_window invalid dimensions {width}x{height}"));
    }
    if let Err(err) = state.presenter.attach(new_win, width, height) {
        // SAFETY: Releasing caller-owned ANativeWindow ref on attach failure.
        unsafe { ndk_sys::ANativeWindow_release(new_win.as_ptr().cast()) };
        return Err(err);
    }
    if let Some(prev) = state.window.replace(new_win) {
        // SAFETY: Presenter detached `prev` inside `attach()`; releasing our old owned ref.
        unsafe { ndk_sys::ANativeWindow_release(prev.as_ptr().cast()) };
    }
    if state.width != width || state.height != height {
        state.viewport = DisplayViewport::default();
    }
    state.width = width;
    state.height = height;
    state.shared.attached.store(true, Ordering::Release);
    Ok(())
}

fn detach_state(state: &mut ThreadState) {
    state.shared.attached.store(false, Ordering::Release);
    state.presenter.detach();
    if let Some(prev) = state.window.take() {
        // SAFETY: Presenter synchronously unbound `prev` inside `detach()`; safe to release.
        unsafe { ndk_sys::ANativeWindow_release(prev.as_ptr().cast()) };
    }
    state.width = 0;
    state.height = 0;
}

fn drain_evictions(state: &mut ThreadState) {
    let handles = {
        let mut guard = state
            .shared
            .evictions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return;
        }
        std::mem::take(&mut *guard)
    };
    state.presenter.evict_handles(&handles);
}

unsafe extern "C" fn choreographer_frame_callback(
    frame_time_nanos: libc::c_long,
    data: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: Callback executes strictly on the VSYNC thread inside `ALooper_pollOnce`,
    // where `data` points to the live `ThreadState` owned by `vsync_thread_main`.
    let state = unsafe { &mut *(data.cast::<ThreadState>()) };
    state
        .shared
        .choreographer_scheduled
        .store(false, Ordering::Release);
    if state.shared.stop.load(Ordering::Acquire) {
        return;
    }
    if process_control_commands(state) {
        return;
    }
    drain_evictions(state);

    let Some(scene) = state
        .shared
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return;
    };

    if state.window.is_none() || state.width <= 0 || state.height <= 0 {
        (state.shared.on_frame_result)(FrameResult::Discarded {
            seq: scene.frame_seq,
        });
        return;
    }

    let vsync_ts = if frame_time_nanos > 0 {
        frame_time_nanos as u64
    } else {
        monotonic_time_ns()
    };

    let layers = apply_viewport(scene.layers, state.width, state.height, state.viewport);
    match state.presenter.present(
        scene.frame_seq,
        layers,
        state.width,
        state.height,
        vsync_ts,
        &state.shared.on_frame_result,
    ) {
        PresentOutcome::Immediate(result) => {
            if matches!(result, FrameResult::Discarded { .. }) {
                error!(
                    "presenter({:?}) discarded frame seq={}",
                    state.presenter.tier(),
                    scene.frame_seq
                );
            }
            (state.shared.on_frame_result)(result);
        }
        PresentOutcome::AsyncDispatched => {
            (state.shared.on_frame_result)(FrameResult::Submitted {
                seq: scene.frame_seq,
            });
        }
    }
}

fn apply_viewport(
    layers: Vec<RosettaComposeLayer>,
    fb_width: i32,
    fb_height: i32,
    viewport: DisplayViewport,
) -> Vec<RosettaComposeLayer> {
    if !viewport.is_zoomed() {
        return layers;
    }
    let mut out = Vec::with_capacity(layers.len());
    for mut layer in layers {
        let geom = LayerGeometry {
            dst_left: layer.dst_left,
            dst_top: layer.dst_top,
            dst_right: layer.dst_right,
            dst_bottom: layer.dst_bottom,
            src_left: layer.src_left,
            src_top: layer.src_top,
            src_right: layer.src_right,
            src_bottom: layer.src_bottom,
            transform: layer.transform,
            is_textured: layer.compose_mode == ROSETTA_COMPOSE_DEVICE,
        };
        if let Some(mapped) = transform_layer(geom, fb_width, fb_height, viewport) {
            layer.dst_left = mapped.dst_left;
            layer.dst_top = mapped.dst_top;
            layer.dst_right = mapped.dst_right;
            layer.dst_bottom = mapped.dst_bottom;
            layer.src_left = mapped.src_left;
            layer.src_top = mapped.src_top;
            layer.src_right = mapped.src_right;
            layer.src_bottom = mapped.src_bottom;
            layer.damage_rect = None;
            layer.flags &= !ROSETTA_LAYER_FLAG_DIRECT_SCANOUT;
            out.push(layer);
        }
    }
    out
}

fn monotonic_time_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
