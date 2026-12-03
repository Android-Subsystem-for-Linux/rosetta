//! UniFFI-exported DisplaySession orchestrating hardware probe, Kumquat GPU server,
//! control SEQPACKET server, AChoreographer VSYNC presenter, and input forwarder.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use log::info;

use crate::control::{ControlEvents, ControlSender, ControlServer, DisplayConfig};
use crate::input::InputServer;
use crate::kumquat::KumquatServer;
use crate::probe;
use crate::proto::pb;
use crate::vsync::VsyncPresenter;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum DisplayError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl DisplayError {
    fn msg(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeGpuInfo {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
}

#[uniffi::export(callback_interface)]
pub trait DisplayCallbacks: Send + Sync {
    fn on_connected(&self, connected: bool);
    fn on_clipboard(&self, mime_type: String, data: Vec<u8>);
    fn on_pointer_lock(&self, locked: bool);
    fn on_ime_state(&self, active: bool, cursor_x: i32, cursor_y: i32, width: i32, height: i32);
}

struct CallbackAdapter(Box<dyn DisplayCallbacks>);

impl ControlEvents for CallbackAdapter {
    fn on_connected(&self, connected: bool) {
        self.0.on_connected(connected);
    }

    fn on_clipboard(&self, mime_type: String, data: Vec<u8>) {
        self.0.on_clipboard(mime_type, data);
    }

    fn on_pointer_lock(&self, locked: bool) {
        self.0.on_pointer_lock(locked);
    }

    fn on_ime_state(&self, active: bool, x: i32, y: i32, width: i32, height: i32) {
        self.0.on_ime_state(active, x, y, width, height);
    }
}

struct RunningSession {
    presenter: Arc<VsyncPresenter>,
    control: ControlServer,
    input: InputServer,
    kumquat: KumquatServer,
}

#[derive(uniffi::Object)]
pub struct NativeDisplaySession {
    gpu_info: NativeGpuInfo,
    inner: Mutex<Option<RunningSession>>,
}

#[uniffi::export]
impl NativeDisplaySession {
    #[uniffi::constructor]
    pub fn open(
        socket_dir: String,
        callbacks: Box<dyn DisplayCallbacks>,
    ) -> Result<Arc<Self>, DisplayError> {
        crate::init_android_logger();

        let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
        info!(
            "probed host GPU: vendor='{}' renderer='{}' version='{}'",
            probed.vendor, probed.renderer, probed.version
        );

        let dir = PathBuf::from(&socket_dir);
        std::fs::create_dir_all(&dir).map_err(|e| {
            DisplayError::msg(format!("create display socket dir {socket_dir}: {e}"))
        })?;

        let kumquat = KumquatServer::start(dir.join("gpu")).map_err(DisplayError::msg)?;
        let gpu_info = kumquat.gpu_info().clone();
        let resolved_info = NativeGpuInfo {
            vendor: if gpu_info.vendor.is_empty() {
                probed.vendor
            } else {
                gpu_info.vendor
            },
            renderer: if gpu_info.renderer.is_empty() {
                probed.renderer
            } else {
                gpu_info.renderer
            },
            version: if gpu_info.version.is_empty() {
                probed.version
            } else {
                gpu_info.version
            },
        };

        let sender = Arc::new(ControlSender::new());
        let frame_sender = Arc::clone(&sender);
        let presenter = Arc::new(
            VsyncPresenter::start(Arc::new(move |frame_seq, vsync_time_ns| {
                frame_sender.send_message(&pb::HostMessage {
                    payload: Some(pb::host_message::Payload::FrameDone(pb::FrameDone {
                        frame_seq,
                        vsync_time_ns,
                    })),
                });
            }))
            .map_err(DisplayError::msg)?,
        );

        let events: Arc<dyn ControlEvents> = Arc::new(CallbackAdapter(callbacks));
        let control = ControlServer::start(
            dir.join("control"),
            sender,
            Arc::clone(&presenter),
            crate::bridge::GpuDeviceInfo {
                vendor: resolved_info.vendor.clone(),
                renderer: resolved_info.renderer.clone(),
                version: resolved_info.version.clone(),
            },
            events,
        )
        .map_err(DisplayError::msg)?;

        let input = InputServer::start(dir.join("input")).map_err(DisplayError::msg)?;

        Ok(Arc::new(Self {
            gpu_info: resolved_info,
            inner: Mutex::new(Some(RunningSession {
                presenter,
                control,
                input,
                kumquat,
            })),
        }))
    }

    pub fn gpu_info(&self) -> NativeGpuInfo {
        self.gpu_info.clone()
    }

    /// Attaches an owned `ANativeWindow*` handle produced by `NativeDisplaySurface.fromSurface`.
    pub fn attach_window(
        &self,
        native_window: u64,
        width: i32,
        height: i32,
        refresh_mhz: i32,
        scale: f32,
    ) -> Result<(), DisplayError> {
        let win_ptr = native_window as usize as *mut c_void;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(running) = guard.as_ref() else {
            if !win_ptr.is_null() {
                // SAFETY: Releasing caller-owned ANativeWindow ref when session is already closed.
                unsafe { ndk_sys::ANativeWindow_release(win_ptr.cast()) };
            }
            return Err(DisplayError::msg("display session is closed"));
        };
        // SAFETY: `native_window` is an owned ANativeWindow* from JNI `ANativeWindow_fromSurface`.
        unsafe { running.presenter.attach_window(win_ptr, width, height) }
            .map_err(DisplayError::msg)?;
        running.control.update_configure(DisplayConfig {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            refresh_mhz: refresh_mhz.max(1_000) as u32,
            scale: if scale > 0.0 { scale } else { 1.0 },
        });
        running.control.send_visibility(true);
        Ok(())
    }

    pub fn update_scale(&self, scale: f32) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running
                .control
                .update_scale(if scale > 0.0 { scale } else { 1.0 });
        }
    }

    pub fn set_viewport(&self, zoom: f32, pan_x: f32, pan_y: f32) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.presenter.set_viewport(zoom, pan_x, pan_y);
        }
    }

    /// Synchronously detaches the active `ANativeWindow` before `surfaceDestroyed` returns.
    pub fn detach_window(&self) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(running) = guard.as_ref() else {
            return;
        };
        running.control.send_visibility(false);
        running.presenter.detach_window();
    }

    pub fn send_input_events(&self, events: Vec<u8>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.input.send_events(&events);
        }
    }

    pub fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.control.send_clipboard(mime_type, data);
        }
    }

    pub fn send_ime_commit(
        &self,
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    ) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.control.send_ime_commit(
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before,
                delete_after,
            );
        }
    }

    pub fn shutdown(&self) {
        let Some(mut running) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        running.input.stop();
        running.control.stop();
        if let Some(presenter) = Arc::get_mut(&mut running.presenter) {
            presenter.stop();
        } else {
            running.presenter.detach_window();
        }
        running.kumquat.stop();
    }
}
