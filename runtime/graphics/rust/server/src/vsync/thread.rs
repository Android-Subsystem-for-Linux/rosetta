//! Dedicated `asl-vsync` thread event loop, Choreographer callback (Display 0),
//! `latchTime`-aligned external-display VBlank pacing, ADPF updates, and frame presentation
//! state machine.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use asl_ndk_compat::adpf::AdpfSession;
use asl_ndk_compat::system::current_thread_tid;
use log::error;
use ndk::looper::{ForeignLooper, ThreadLooper};
use ndk::native_window::NativeWindow;

use super::pacing::{ExternalVblankPacer, ExternalVblankPoll};
use super::{ControlCmd, PendingScene, SharedState};
use crate::adpf::{FramePacingTracker, collect_render_tids};
use crate::bridge::FrameResult;
use crate::presenter::ahb_2d::Native2dStore;
use crate::presenter::{
    FramePresenter, PresentOutcome, PresentTarget, PresenterTier, create_presenter,
};
use crate::util::{MutexUnpoisonExt, monotonic_time_ns};
use crate::viewport::DisplayViewport;

struct ThreadState {
    shared: Arc<SharedState>,
    vsync_tid: i32,
    presenter: Box<dyn FramePresenter>,
    window: Option<NativeWindow>,
    surface_width: i32,
    surface_height: i32,
    is_external: bool,
    viewport: DisplayViewport,
    pacing: FramePacingTracker,
    external_vblank: ExternalVblankPacer,
    adpf: Option<AdpfSession>,
}

pub(super) fn vsync_thread_main(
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
        surface_width: 0,
        surface_height: 0,
        is_external: false,
        viewport: DisplayViewport::default(),
        pacing: FramePacingTracker::new(60_000),
        external_vblank: ExternalVblankPacer::new(),
        adpf: None,
    }));

    while !shared.stop.load(Ordering::Acquire) {
        let poll_timeout = {
            // SAFETY: `state_ptr` is uniquely accessed on the VSYNC thread outside `poll_once()`,
            // keeping its borrow strictly disjoint from `choreographer_frame_callback`.
            let state = unsafe { &mut *state_ptr };
            tick_vsync_loop(state, choreographer, state_ptr)
        };
        if let Some(timeout) = poll_timeout {
            let _ = thread_looper.poll_once_timeout(timeout);
        } else {
            let _ = thread_looper.poll_once();
        }
    }

    // SAFETY: Loop has exited and no further `poll_once()` or Choreographer callback will run.
    let mut state = unsafe { Box::from_raw(state_ptr) };
    detach_state(&mut state);
}

fn tick_vsync_loop(
    state: &mut ThreadState,
    choreographer: *mut ndk_sys::AChoreographer,
    state_ptr: *mut ThreadState,
) -> Option<Duration> {
    process_control_commands(state);
    drain_evictions(state);

    // `ASurfaceControl` transactions are latched atomically by SurfaceFlinger at the next
    // hardware VSYNC; applying immediately avoids an extra 0..1 VSYNC client queueing delay.
    // When presenting through EGL (either Tier 2 `NativeEgl` or `SurfaceControlPresenter`
    // in `window_egl_mode`), wait for VBlank pacing instead of spinning with `eglSwapInterval(0)`.
    if !state.presenter.needs_choreographer_pacing()
        && let Some(scene) = take_pending_scene(&state.shared)
    {
        present_scene(state, scene, monotonic_time_ns());
    }

    let vblank_timeout = if state.is_external {
        drive_external_vblank(state, monotonic_time_ns())
    } else {
        schedule_choreographer_if_needed(state, choreographer, state_ptr);
        None
    };

    let now_ns = monotonic_time_ns();
    if let Some(clear_hz) = state.pacing.check_idle(now_ns) {
        state.shared.pacing_active.store(false, Ordering::Release);
        state.presenter.set_frame_rate(clear_hz);
    }

    let idle_timeout = state.pacing.idle_timeout_remaining(now_ns);
    match (idle_timeout, vblank_timeout) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn schedule_choreographer_if_needed(
    state: &ThreadState,
    choreographer: *mut ndk_sys::AChoreographer,
    state_ptr: *mut ThreadState,
) {
    let need_choreographer = state.shared.vblank_requested.load(Ordering::Acquire)
        || (state.presenter.needs_choreographer_pacing()
            && state.shared.pending.lock_unpoison().is_some());
    if need_choreographer
        && !state
            .shared
            .choreographer_scheduled
            .swap(true, Ordering::AcqRel)
    {
        // SAFETY: `choreographer` belongs to this thread's ALooper and `state_ptr` stays
        // valid until after `vsync_thread_main`'s loop exits and no further `poll_once` runs.
        unsafe {
            ndk_sys::AChoreographer_postFrameCallback(
                choreographer,
                Some(choreographer_frame_callback),
                state_ptr.cast::<c_void>(),
            );
        }
    }
}

fn needs_vblank_tick(state: &ThreadState) -> bool {
    state.shared.vblank_requested.load(Ordering::Acquire)
        || (state.presenter.needs_choreographer_pacing()
            && state.shared.pending.lock_unpoison().is_some())
}

fn drive_external_vblank(state: &mut ThreadState, now_ns: u64) -> Option<Duration> {
    if !needs_vblank_tick(state) {
        state.external_vblank.cancel_pending();
        return None;
    }
    let last_latch_ns = state.shared.last_latch_ns.load(Ordering::Acquire);
    let refresh_mhz = state.pacing.refresh_mhz();
    match state
        .external_vblank
        .poll(now_ns, last_latch_ns, refresh_mhz)
    {
        ExternalVblankPoll::Wait(dur) => Some(dur),
        ExternalVblankPoll::Ready { vsync_ts_ns } => {
            if state.shared.vblank_requested.swap(false, Ordering::AcqRel) {
                (state.shared.on_vblank)(vsync_ts_ns);
            }
            if state.presenter.needs_choreographer_pacing()
                && let Some(scene) = take_pending_scene(&state.shared)
            {
                present_scene(state, scene, vsync_ts_ns);
            }
            if needs_vblank_tick(state) {
                let after_ns = monotonic_time_ns();
                let latch_ns = state.shared.last_latch_ns.load(Ordering::Acquire);
                match state
                    .external_vblank
                    .poll(after_ns, latch_ns, state.pacing.refresh_mhz())
                {
                    ExternalVblankPoll::Wait(dur) => Some(dur),
                    ExternalVblankPoll::Ready { .. } => Some(Duration::from_millis(1)),
                }
            } else {
                None
            }
        }
    }
}

fn process_control_commands(state: &mut ThreadState) {
    loop {
        let cmd = state.shared.commands.lock_unpoison().pop_front();
        let Some(cmd) = cmd else {
            break;
        };
        match cmd {
            ControlCmd::Attach {
                window,
                surface_width,
                surface_height,
                refresh_mhz,
                is_external,
                reply,
            } => {
                let res = attach_state(
                    state,
                    window,
                    surface_width,
                    surface_height,
                    refresh_mhz,
                    is_external,
                );
                let _ = reply.send(res);
            }
            ControlCmd::Detach { reply } => {
                detach_state(state);
                let _ = reply.send(());
            }
            ControlCmd::SetRefreshRate(refresh_mhz) => {
                let (new_target, active_vote) = state.pacing.set_refresh_mhz(refresh_mhz);
                if new_target.is_some() {
                    state.external_vblank.cancel_pending();
                }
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
    surface_width: i32,
    surface_height: i32,
    refresh_mhz: u32,
    is_external: bool,
) -> Result<(), String> {
    if surface_width <= 0 || surface_height <= 0 {
        return Err(format!(
            "attach_window invalid surface dimensions {surface_width}x{surface_height}"
        ));
    }
    if let Err(err) = state
        .presenter
        .attach(new_win.ptr(), surface_width, surface_height)
    {
        detach_state(state);
        return Err(err);
    }
    let _prev = state.window.replace(new_win);
    if state.surface_width != surface_width
        || state.surface_height != surface_height
        || state.is_external != is_external
    {
        state.viewport = DisplayViewport::default();
    }
    state.surface_width = surface_width;
    state.surface_height = surface_height;
    state.is_external = is_external;
    state.external_vblank.reset();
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
    state
        .shared
        .attach_time_ns
        .store(monotonic_time_ns(), Ordering::Release);
    state.shared.last_latch_ns.store(0, Ordering::Release);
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
    state
        .shared
        .vblank_requested
        .store(false, Ordering::Release);
    state.shared.last_latch_ns.store(0, Ordering::Release);
    if let Some(clear_hz) = state.pacing.on_detach() {
        state.presenter.set_frame_rate(clear_hz);
    }
    state.adpf = None;
    state.presenter.detach();
    drop(state.window.take());
    state.surface_width = 0;
    state.surface_height = 0;
    state.is_external = false;
    state.external_vblank.reset();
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
        let mut guard = state.shared.evictions.lock_unpoison();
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
    if state.is_external {
        return;
    }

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
    shared.pending.lock_unpoison().take()
}

fn present_scene(state: &mut ThreadState, scene: PendingScene, vsync_ts: u64) {
    if state.window.is_none()
        || state.surface_width <= 0
        || state.surface_height <= 0
        || scene.kms_width <= 0
        || scene.kms_height <= 0
    {
        (state.shared.on_frame_result)(FrameResult::Discarded {
            seq: scene.frame_seq,
        });
        return;
    }

    let frame_start_ns = monotonic_time_ns();
    let target = PresentTarget {
        kms_width: scene.kms_width,
        kms_height: scene.kms_height,
        surface_width: state.surface_width,
        surface_height: state.surface_height,
        viewport: state.viewport,
    };
    let outcome = state.presenter.present(
        scene.frame_seq,
        scene.layers,
        target,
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
