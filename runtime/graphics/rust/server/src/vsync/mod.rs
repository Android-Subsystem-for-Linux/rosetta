//! VSYNC-paced scene presenter powered by Android NDK `ALooper` + `AChoreographer`.
//!
//! All `FramePresenter` operations (`attach`, `detach`, `present`, `evict_handles`) execute
//! exclusively on the dedicated `asl-vsync` thread so native EGL contexts never migrate
//! threads, `ANativeWindow` lifecycle never touches AEMU `FrameBuffer` locks, and idle scenes
//! cause zero VSYNC wakeups.

mod thread;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self as std_thread, JoinHandle};

use ndk::looper::ForeignLooper;
use ndk::native_window::NativeWindow;
use tokio::sync::oneshot;

use crate::bridge::{AslComposeLayer, FrameResult};
use crate::presenter::FrameResultFn;
use crate::presenter::ahb_2d::Native2dStore;
use crate::util::MutexUnpoisonExt;
use crate::viewport::DisplayViewport;

pub struct PendingScene {
    pub frame_seq: u64,
    pub layers: Vec<AslComposeLayer>,
}

pub(super) type RedrawFn = Arc<dyn Fn() + Send + Sync>;
pub(super) type VblankFn = Arc<dyn Fn(u64) + Send + Sync>;

pub(super) enum ControlCmd {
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

pub(super) struct SharedState {
    pub(super) commands: Mutex<VecDeque<ControlCmd>>,
    pub(super) pending: Mutex<Option<PendingScene>>,
    pub(super) evictions: Mutex<Vec<u32>>,
    pub(super) attached: AtomicBool,
    pub(super) adpf_enabled: AtomicBool,
    pub(super) adpf_workload_hint_enabled: AtomicBool,
    pub(super) pacing_active: AtomicBool,
    pub(super) refresh_threads_pending: AtomicBool,
    pub(super) input_activity_pending: AtomicBool,
    pub(super) choreographer_scheduled: AtomicBool,
    pub(super) vblank_requested: AtomicBool,
    pub(super) stop: AtomicBool,
    pub(super) on_frame_result: FrameResultFn,
    pub(super) on_vblank: VblankFn,
    pub(super) on_redraw_needed: RedrawFn,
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
        let handle = std_thread::Builder::new()
            .name("asl-vsync".into())
            .spawn(move || thread::vsync_thread_main(&loop_shared, &ahb_2d, &tx))
            .map_err(|e| format!("spawn vsync thread: {e}"))?;

        let looper = rx
            .recv()
            .map_err(|_| "vsync thread exited before initialization".to_string())??;

        Ok(Self {
            shared,
            looper,
            thread: Mutex::new(Some(handle)),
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
        if let Some(pending) = self.shared.pending.lock_unpoison().take() {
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
        self.shared.evictions.lock_unpoison().push(cb_handle);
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
            let mut guard = self.shared.pending.lock_unpoison();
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
        let handle = self.thread.lock_unpoison().take();
        if let Some(handle) = handle {
            self.shared.stop.store(true, Ordering::Release);
            self.wake_looper();
            let _ = handle.join();
        }
    }

    fn push_command(&self, cmd: ControlCmd) {
        self.shared.commands.lock_unpoison().push_back(cmd);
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
