//! VSYNC-paced scene presenter powered by Android NDK `ALooper` + `AChoreographer`.
//!
//! All `FramePresenter` operations (`attach`, `detach`, `present`, `evict_handles`) execute
//! exclusively on the dedicated `asl-vsync` thread so native EGL contexts never migrate
//! threads, `ANativeWindow` lifecycle never touches AEMU `FrameBuffer` locks, and idle scenes
//! cause zero VSYNC wakeups.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use asl_ndk_compat::adpf::AdpfSession;
use asl_ndk_compat::system::current_thread_tid;
use log::error;
use ndk::looper::{ForeignLooper, ThreadLooper};
use ndk::native_window::NativeWindow;
use tokio::sync::oneshot;

use crate::adpf::{FramePacingTracker, collect_render_tids};
use crate::bridge::{AslComposeLayer, FrameResult};
use crate::presenter::ahb_2d::Native2dStore;
use crate::presenter::{
    FramePresenter, FrameResultFn, PresentOutcome, PresenterTier, create_presenter,
};
use crate::viewport::{DisplayViewport, apply_viewport_layers};

pub struct PendingScene {
    pub frame_seq: u64,
    pub layers: Vec<AslComposeLayer>,
}

type RedrawFn = Arc<dyn Fn() + Send + Sync>;
type VblankFn = Arc<dyn Fn(u64) + Send + Sync>;

enum ControlCmd {
    Attach {
        window: NativeWindow,
        width: i32,
        height: i32,
        refresh_mhz: u32,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Detach {
        reply: oneshot::Sender<()>,
    },
    SetRefreshRate(u32),
    SetViewport {
        viewport: DisplayViewport,
    },
    RefreshRenderThreads,
    InputActivity,
}

struct SharedState {
    commands: Mutex<VecDeque<ControlCmd>>,
    pending: Mutex<Option<PendingScene>>,
    evictions: Mutex<Vec<u32>>,
    attached: AtomicBool,
    adpf_enabled: AtomicBool,
    adpf_workload_hint_enabled: AtomicBool,
    pacing_active: AtomicBool,
    refresh_threads_pending: AtomicBool,
    input_activity_pending: AtomicBool,
    choreographer_scheduled: AtomicBool,
    vblank_requested: AtomicBool,
    stop: AtomicBool,
    on_frame_result: FrameResultFn,
    on_vblank: VblankFn,
    on_redraw_needed: RedrawFn,
}

struct ThreadState {
    shared: Arc<SharedState>,
    vsync_tid: i32,
    presenter: Box<dyn FramePresenter>,
    window: Option<NativeWindow>,
    width: i32,
    height: i32,
    viewport: DisplayViewport,
    pacing: FramePacingTracker,
    adpf: Option<AdpfSession>,
}

pub struct VsyncPresenter {
    shared: Arc<SharedState>,
    looper: ForeignLooper,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl VsyncPresenter {
    pub fn start(
        ahb_2d: Arc<Native2dStore>,
        on_frame_result: FrameResultFn,
        on_vblank: VblankFn,
        on_redraw_needed: RedrawFn,
    ) -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            commands: Mutex::new(VecDeque::new()),
            pending: Mutex::new(None),
            evictions: Mutex::new(Vec::new()),
            attached: AtomicBool::new(false),
            adpf_enabled: AtomicBool::new(false),
            adpf_workload_hint_enabled: AtomicBool::new(false),
            pacing_active: AtomicBool::new(false),
            refresh_threads_pending: AtomicBool::new(false),
            input_activity_pending: AtomicBool::new(false),
            choreographer_scheduled: AtomicBool::new(false),
            vblank_requested: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            on_frame_result,
            on_vblank,
            on_redraw_needed,
        });

        let (tx, rx) = mpsc::sync_channel::<Result<ForeignLooper, String>>(1);
        let loop_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("asl-vsync".into())
            .spawn(move || vsync_thread_main(&loop_shared, &ahb_2d, &tx))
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

    /// Takes ownership of a `NativeWindow` (from `ANativeWindow_fromSurface`) and attaches it
    /// asynchronously on the `asl-vsync` thread without blocking the caller.
    pub async fn attach_window_async(
        &self,
        window: Option<NativeWindow>,
        width: i32,
        height: i32,
        refresh_mhz: u32,
    ) -> Result<(), String> {
        let Some(window) = window else {
            return Err("attach_window called with null ANativeWindow".into());
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        self.push_command(ControlCmd::Attach {
            window,
            width,
            height,
            refresh_mhz,
            reply: reply_tx,
        });
        reply_rx
            .await
            .map_err(|_| "vsync thread terminated during attach_window".to_string())?
    }

    /// Asynchronously detaches any attached `ANativeWindow` on the `asl-vsync` thread.
    pub async fn detach_window_async(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.push_command(ControlCmd::Detach { reply: reply_tx });
        let _ = reply_rx.await;
        if let Some(pending) = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    pub fn set_refresh_rate(&self, refresh_mhz: u32) {
        if refresh_mhz >= 1_000 {
            self.push_command(ControlCmd::SetRefreshRate(refresh_mhz));
        }
    }

    pub fn evict_handle(&self, cb_handle: u32) {
        if cb_handle == 0 {
            return;
        }
        self.shared
            .evictions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(cb_handle);
        self.wake_looper();
    }

    pub fn is_attached(&self) -> bool {
        self.shared.attached.load(Ordering::Acquire)
    }

    /// Requests an event-driven refresh of the ADPF session's render thread set (`asl-vsync`,
    /// `RenderThread*`, `asl-kq-*`). Zero overhead when ADPF is unavailable or detached.
    pub fn refresh_render_threads(&self) {
        if !self.shared.adpf_enabled.load(Ordering::Acquire) {
            return;
        }
        if self
            .shared
            .refresh_threads_pending
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        self.push_command(ControlCmd::RefreshRenderThreads);
    }

    /// Hints ADPF (API 36+ only) on touch/key/mouse activity while waking from idle.
    /// Zero wakeups when API < 36, ADPF is unavailable, or frames are already actively pacing.
    pub fn notify_input_activity(&self) {
        if !self
            .shared
            .adpf_workload_hint_enabled
            .load(Ordering::Acquire)
            || self.shared.pacing_active.load(Ordering::Acquire)
        {
            return;
        }
        if self
            .shared
            .input_activity_pending
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        self.push_command(ControlCmd::InputActivity);
    }

    /// Requests a one-shot `AChoreographer` VSYNC timestamp callback for idle `DRM_IOCTL_WAIT_VBLANK`.
    pub fn request_vblank(&self) {
        if !self.is_attached() {
            return;
        }
        self.shared.vblank_requested.store(true, Ordering::Release);
        self.wake_looper();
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
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            self.shared.stop.store(true, Ordering::Release);
            self.wake_looper();
            let _ = handle.join();
        }
    }

    fn push_command(&self, cmd: ControlCmd) {
        self.shared
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(cmd);
        self.wake_looper();
    }

    fn wake_looper(&self) {
        self.looper.wake();
    }
}

impl Drop for VsyncPresenter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn vsync_thread_main(
    shared: &Arc<SharedState>,
    ahb_2d: &Arc<Native2dStore>,
    ready: &mpsc::SyncSender<Result<ForeignLooper, String>>,
) {
    let thread_looper = ThreadLooper::prepare();

    // SAFETY: Thread has a prepared ALooper, so `AChoreographer_getInstance` returns its instance.
    let choreographer = unsafe { ndk_sys::AChoreographer_getInstance() };
    if choreographer.is_null() {
        let _ = ready.send(Err("AChoreographer_getInstance returned null".into()));
        return;
    }

    let presenter = match create_presenter(Arc::clone(ahb_2d)) {
        Ok(p) => p,
        Err(err) => {
            let _ = ready.send(Err(format!("create display presenter failed: {err}")));
            return;
        }
    };
    ahb_2d.set_allow_gpu_swizzle(presenter.tier() == PresenterTier::NativeEgl);

    if ready.send(Ok(thread_looper.as_foreign().clone())).is_err() {
        return;
    }

    let state_ptr = Box::into_raw(Box::new(ThreadState {
        shared: Arc::clone(shared),
        vsync_tid: current_thread_tid(),
        presenter,
        window: None,
        width: 0,
        height: 0,
        viewport: DisplayViewport::default(),
        pacing: FramePacingTracker::new(60_000),
        adpf: None,
    }));

    while !shared.stop.load(Ordering::Acquire) {
        let idle_timeout = {
            // SAFETY: `state_ptr` is uniquely accessed on the VSYNC thread outside `poll_once()`,
            // keeping its borrow strictly disjoint from `choreographer_frame_callback`.
            let state = unsafe { &mut *state_ptr };
            process_control_commands(state);
            drain_evictions(state);

            // `ASurfaceControl` transactions are latched atomically by SurfaceFlinger at the next
            // hardware VSYNC; applying immediately avoids an extra 0..1 VSYNC client queueing delay.
            if state.presenter.tier() == PresenterTier::SurfaceControl
                && let Some(scene) = take_pending_scene(shared)
            {
                present_scene(state, scene, monotonic_time_ns());
            }

            let now_ns = monotonic_time_ns();
            if let Some(clear_hz) = state.pacing.check_idle(now_ns) {
                state.shared.pacing_active.store(false, Ordering::Release);
                state.presenter.set_frame_rate(clear_hz);
            }

            let need_choreographer = shared.vblank_requested.load(Ordering::Acquire)
                || (state.presenter.tier() != PresenterTier::SurfaceControl
                    && shared
                        .pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_some());
            if need_choreographer && !shared.choreographer_scheduled.swap(true, Ordering::AcqRel) {
                // SAFETY: `choreographer` belongs to this thread's ALooper and `state_ptr` stays
                // valid until after this loop exits and no further `poll_once` runs.
                unsafe {
                    ndk_sys::AChoreographer_postFrameCallback(
                        choreographer,
                        Some(choreographer_frame_callback),
                        state_ptr.cast::<c_void>(),
                    );
                }
            }
            state.pacing.idle_timeout_remaining(now_ns)
        };
        if let Some(timeout) = idle_timeout {
            let _ = thread_looper.poll_once_timeout(timeout);
        } else {
            let _ = thread_looper.poll_once();
        }
    }

    // SAFETY: Loop has exited and no further `poll_once()` or Choreographer callback will run.
    let mut state = unsafe { Box::from_raw(state_ptr) };
    detach_state(&mut state);
}

fn process_control_commands(state: &mut ThreadState) {
    loop {
        let cmd = state
            .shared
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        let Some(cmd) = cmd else {
            break;
        };
        match cmd {
            ControlCmd::Attach {
                window,
                width,
                height,
                refresh_mhz,
                reply,
            } => {
                let res = attach_state(state, window, width, height, refresh_mhz);
                let _ = reply.send(res);
            }
            ControlCmd::Detach { reply } => {
                detach_state(state);
                let _ = reply.send(());
            }
            ControlCmd::SetRefreshRate(refresh_mhz) => {
                let (new_target, active_vote) = state.pacing.set_refresh_mhz(refresh_mhz);
                if let Some(target_ns) = new_target
                    && let Some(adpf) = state.adpf.as_mut()
                {
                    adpf.update_target_duration(target_ns);
                }
                if let Some(hz) = active_vote {
                    state.presenter.set_frame_rate(hz);
                }
            }
            ControlCmd::SetViewport { viewport } => {
                if state.viewport != viewport {
                    state.viewport = viewport;
                    if state.window.is_some() {
                        (state.shared.on_redraw_needed)();
                    }
                }
            }
            ControlCmd::RefreshRenderThreads => {
                state
                    .shared
                    .refresh_threads_pending
                    .store(false, Ordering::Release);
                if let Some(adpf) = state.adpf.as_mut() {
                    refresh_adpf_threads(adpf, state.vsync_tid);
                }
            }
            ControlCmd::InputActivity => {
                state
                    .shared
                    .input_activity_pending
                    .store(false, Ordering::Release);
                if !state.pacing.is_active()
                    && let Some(adpf) = state.adpf.as_mut()
                {
                    adpf.notify_input_burst(monotonic_time_ns());
                }
            }
        }
    }
}

fn attach_state(
    state: &mut ThreadState,
    new_win: NativeWindow,
    width: i32,
    height: i32,
    refresh_mhz: u32,
) -> Result<(), String> {
    if width <= 0 || height <= 0 {
        return Err(format!("attach_window invalid dimensions {width}x{height}"));
    }
    if let Err(err) = state
        .presenter
        .attach(new_win.ptr().cast::<c_void>(), width, height)
    {
        detach_state(state);
        return Err(err);
    }
    let _prev = state.window.replace(new_win);
    if state.width != width || state.height != height {
        state.viewport = DisplayViewport::default();
    }
    state.width = width;
    state.height = height;
    let _ = state.pacing.on_detach();
    state.shared.pacing_active.store(false, Ordering::Release);
    let _ = state.pacing.set_refresh_mhz(refresh_mhz);
    state.adpf = None;
    if AdpfSession::is_supported() {
        let tids = collect_render_tids(state.vsync_tid);
        state.adpf = AdpfSession::try_open(&tids, state.pacing.target_duration_ns());
    }
    let adpf_enabled = state.adpf.is_some();
    let workload_hint_enabled = state
        .adpf
        .as_ref()
        .is_some_and(AdpfSession::supports_workload_hints);
    state
        .shared
        .adpf_enabled
        .store(adpf_enabled, Ordering::Release);
    state
        .shared
        .adpf_workload_hint_enabled
        .store(workload_hint_enabled, Ordering::Release);
    state
        .shared
        .refresh_threads_pending
        .store(false, Ordering::Release);
    state
        .shared
        .input_activity_pending
        .store(false, Ordering::Release);
    state.shared.attached.store(true, Ordering::Release);
    Ok(())
}

fn detach_state(state: &mut ThreadState) {
    state.shared.attached.store(false, Ordering::Release);
    state.shared.adpf_enabled.store(false, Ordering::Release);
    state
        .shared
        .adpf_workload_hint_enabled
        .store(false, Ordering::Release);
    state.shared.pacing_active.store(false, Ordering::Release);
    state
        .shared
        .refresh_threads_pending
        .store(false, Ordering::Release);
    state
        .shared
        .input_activity_pending
        .store(false, Ordering::Release);
    if let Some(clear_hz) = state.pacing.on_detach() {
        state.presenter.set_frame_rate(clear_hz);
    }
    state.adpf = None;
    state.presenter.detach();
    drop(state.window.take());
    state.width = 0;
    state.height = 0;
}

fn refresh_adpf_threads(adpf: &mut AdpfSession, vsync_tid: i32) {
    let tids = collect_render_tids(vsync_tid);
    if let Err(rc) = adpf.set_threads(&tids)
        && matches!(rc, libc::EINVAL | libc::EPERM)
    {
        // A worker thread may have exited between scanning `/proc/self/task` and PowerHAL IPC;
        // rescan once so surviving threads still get registered.
        let retry_tids = collect_render_tids(vsync_tid);
        let _ = adpf.set_threads(&retry_tids);
    }
}

fn drain_evictions(state: &mut ThreadState) {
    let handles = {
        let mut guard = state
            .shared
            .evictions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    process_control_commands(state);
    drain_evictions(state);

    let vsync_ts = if frame_time_nanos > 0 {
        frame_time_nanos as u64
    } else {
        monotonic_time_ns()
    };

    if state.shared.vblank_requested.swap(false, Ordering::AcqRel) {
        (state.shared.on_vblank)(vsync_ts);
    }

    let Some(scene) = take_pending_scene(&state.shared) else {
        return;
    };
    present_scene(state, scene, vsync_ts);
}

fn take_pending_scene(shared: &SharedState) -> Option<PendingScene> {
    shared
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

fn present_scene(state: &mut ThreadState, scene: PendingScene, vsync_ts: u64) {
    if state.window.is_none() || state.width <= 0 || state.height <= 0 {
        (state.shared.on_frame_result)(FrameResult::Discarded {
            seq: scene.frame_seq,
        });
        return;
    }

    let frame_start_ns = monotonic_time_ns();
    let layers = apply_viewport_layers(scene.layers, state.width, state.height, state.viewport);
    let outcome = state.presenter.present(
        scene.frame_seq,
        layers,
        state.width,
        state.height,
        vsync_ts,
        &state.shared.on_frame_result,
    );
    let frame_end_ns = monotonic_time_ns();
    match outcome {
        PresentOutcome::Immediate(result) => {
            let discarded = matches!(result, FrameResult::Discarded { .. });
            if discarded {
                error!(
                    "presenter({:?}) discarded frame seq={}",
                    state.presenter.tier(),
                    scene.frame_seq
                );
            } else {
                record_presented_pacing(state, frame_start_ns, frame_end_ns);
            }
            (state.shared.on_frame_result)(result);
        }
        PresentOutcome::AsyncDispatched => {
            record_presented_pacing(state, frame_start_ns, frame_end_ns);
            (state.shared.on_frame_result)(FrameResult::Submitted {
                seq: scene.frame_seq,
            });
        }
    }
}

fn record_presented_pacing(state: &mut ThreadState, frame_start_ns: u64, frame_end_ns: u64) {
    let action = state
        .pacing
        .on_frame_presented(frame_start_ns, frame_end_ns);
    state
        .shared
        .pacing_active
        .store(state.pacing.is_active(), Ordering::Release);
    if let Some(hz) = action.desired_frame_rate_hz {
        state.presenter.set_frame_rate(hz);
    }
    if let Some(work_ns) = action.report_work_ns
        && let Some(adpf) = state.adpf.as_mut()
    {
        adpf.report_work_duration(work_ns, frame_end_ns);
    }
}

fn monotonic_time_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
