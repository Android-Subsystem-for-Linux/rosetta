//! UniFFI-exported `NativeDisplaySession` orchestrating hardware EGL probe, Kumquat GPU
//! server, shared `GpuRegistry`, pure-Rust `WaylandServer`, and `AChoreographer` VSYNC presenter.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use log::info;

use crate::bridge::{self, DisplayBackend, RosettaComposeLayer};
use crate::gpu_registry::GpuRegistry;
use crate::kumquat::KumquatServer;
use crate::presenter::ahb_2d::{Native2dStore, is_native_2d_handle};
use crate::presenter::formats::probe_dmabuf_formats;
use crate::probe;
use crate::syncobj_registry::SyncobjRegistry;
use crate::video::protocol::CodecCap;
use crate::video::server::{
    NativeVideoCodecCap, NativeVideoInputMeta, VideoCallbacks, VideoServer,
};
use crate::video::store::{VideoFrameStore, is_video_frame_handle};
use crate::vsync::{PendingScene, VsyncPresenter};
use crate::wayland::{DisplayConfig, WaylandEvents, WaylandServer};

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
    pub vulkan_supported: bool,
    pub vulkan_device: String,
    pub vulkan_version: String,
    pub zink_capable: bool,
    pub video_decode_supported: bool,
}

#[uniffi::export(callback_interface)]
pub trait DisplayCallbacks: Send + Sync {
    fn on_ready(&self, ready: bool);
    fn on_active_windows(&self, count: i32);
    fn on_clipboard(&self, mime_type: String, data: Vec<u8>);
    fn on_pointer_lock(&self, locked: bool);
    fn on_ime_state(&self, active: bool, cursor_x: i32, cursor_y: i32, width: i32, height: i32);
    fn on_idle_inhibit(&self, inhibited: bool);
}

struct CallbackAdapter(Box<dyn DisplayCallbacks>);

impl WaylandEvents for CallbackAdapter {
    fn on_ready(&self, ready: bool) {
        self.0.on_ready(ready);
    }

    fn on_active_windows(&self, count: i32) {
        self.0.on_active_windows(count);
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

    fn on_idle_inhibit(&self, inhibited: bool) {
        self.0.on_idle_inhibit(inhibited);
    }
}

struct AndroidDisplayBackend {
    ahb_2d: Arc<Native2dStore>,
    video_frames: Arc<VideoFrameStore>,
    presenter: Arc<VsyncPresenter>,
}

impl DisplayBackend for AndroidDisplayBackend {
    fn create_2d_buffer(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32> {
        self.ahb_2d.create(width, height, drm_fourcc)
    }

    fn update_2d_buffer(
        &self,
        cb_handle: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        drm_fourcc: u32,
        pixels: &[u8],
    ) -> Result<(), String> {
        self.ahb_2d
            .update(cb_handle, x, y, width, height, drm_fourcc, pixels)
    }

    fn open_color_buffer(&self, cb_handle: u32) -> bool {
        if is_video_frame_handle(cb_handle) {
            self.video_frames.inc_ref(cb_handle)
        } else if is_native_2d_handle(cb_handle) {
            true
        } else {
            bridge::open_color_buffer(cb_handle)
        }
    }

    fn close_color_buffer(&self, cb_handle: u32) {
        self.presenter.evict_handle(cb_handle);
        if is_video_frame_handle(cb_handle) {
            self.video_frames.release(cb_handle, None);
        } else if is_native_2d_handle(cb_handle) {
            self.ahb_2d.destroy(cb_handle);
        } else {
            bridge::close_color_buffer(cb_handle);
        }
    }

    fn submit_scene(&self, seq: u64, layers: Vec<RosettaComposeLayer>) {
        self.presenter.submit_scene(PendingScene {
            frame_seq: seq,
            layers,
        });
    }
}

struct RunningSession {
    wayland: WaylandServer,
    presenter: Arc<VsyncPresenter>,
    kumquat: KumquatServer,
}

#[derive(uniffi::Object)]
pub struct NativeDisplaySession {
    gpu_info: NativeGpuInfo,
    inner: Mutex<Option<RunningSession>>,
    video: RwLock<Option<Arc<Mutex<VideoServer>>>>,
}

#[uniffi::export]
impl NativeDisplaySession {
    #[uniffi::constructor]
    pub fn open(
        socket_dir: String,
        callbacks: Box<dyn DisplayCallbacks>,
        video_caps: Vec<NativeVideoCodecCap>,
        video_callbacks: Box<dyn VideoCallbacks>,
    ) -> Result<Arc<Self>, DisplayError> {
        crate::init_android_logger();

        let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
        info!(
            "probed host GPU: vendor='{}' renderer='{}' version='{}'",
            probed.vendor, probed.renderer, probed.version
        );
        let probed_vulkan = probe::probe_hardware_vulkan();

        let dir = PathBuf::from(&socket_dir);
        std::fs::create_dir_all(&dir).map_err(|e| {
            DisplayError::msg(format!("create display socket dir {socket_dir}: {e}"))
        })?;

        let gpu_registry = Arc::new(GpuRegistry::new());
        let syncobj_registry = Arc::new(SyncobjRegistry::new());
        let video_frames = Arc::new(VideoFrameStore::new(Arc::clone(&gpu_registry)));
        let codec_caps: Vec<CodecCap> = video_caps
            .into_iter()
            .map(|c| CodecCap {
                codec_id: c.codec_id,
                max_width: c.max_width,
                max_height: c.max_height,
                flags: c.flags,
            })
            .collect();
        let video_server = if !codec_caps.is_empty() {
            let cb_arc: Arc<dyn VideoCallbacks> = Arc::from(video_callbacks);
            match VideoServer::start(
                dir.join("video"),
                codec_caps,
                Arc::clone(&video_frames),
                cb_arc,
            ) {
                Ok(srv) => Some(Arc::new(Mutex::new(srv))),
                Err(err) => {
                    log::warn!("VideoServer disabled: {err}");
                    None
                }
            }
        } else {
            None
        };
        let video_decode_supported = video_server.is_some();

        let kumquat = KumquatServer::start(
            dir.join("gpu"),
            Arc::clone(&gpu_registry),
            Arc::clone(&syncobj_registry),
            probed_vulkan.clone(),
            video_decode_supported,
        )
        .map_err(DisplayError::msg)?;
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
            vulkan_supported: probed_vulkan.is_some(),
            vulkan_device: probed_vulkan
                .as_ref()
                .map(|v| v.device_name.clone())
                .unwrap_or_default(),
            vulkan_version: probed_vulkan
                .as_ref()
                .map(|v| v.api_version_string.clone())
                .unwrap_or_default(),
            zink_capable: probed_vulkan.as_ref().is_some_and(|v| v.zink_capable),
            video_decode_supported,
        };

        let ahb_2d = Arc::new(Native2dStore::with_video_frames(Arc::clone(&video_frames)));
        let (wl_senders, wl_receivers) = WaylandServer::prepare_channels();
        let raw_frame_result = wl_senders.frame_result_sender();
        let video_frames_for_rel = Arc::clone(&video_frames);
        let wrapped_frame_result: crate::presenter::FrameResultFn = Arc::new(move |res| {
            if let crate::bridge::FrameResult::Presented {
                ref release_fences, ..
            } = res
            {
                for (&cb_handle, fence) in release_fences {
                    if is_video_frame_handle(cb_handle)
                        && let Ok(dup_fence) = rustix::io::dup(fence)
                    {
                        video_frames_for_rel.record_release_fence(cb_handle, dup_fence);
                    }
                }
            }
            raw_frame_result(res);
        });
        let presenter = Arc::new(
            VsyncPresenter::start(
                Arc::clone(&ahb_2d),
                wrapped_frame_result,
                wl_senders.redraw_notifier(),
            )
            .map_err(DisplayError::msg)?,
        );

        let backend: Arc<dyn DisplayBackend> = Arc::new(AndroidDisplayBackend {
            ahb_2d,
            video_frames,
            presenter: Arc::clone(&presenter),
        });
        let dmabuf_formats = probe_dmabuf_formats();
        let events: Arc<dyn WaylandEvents> = Arc::new(CallbackAdapter(callbacks));
        let wayland = WaylandServer::start_with_channels(
            dir.join("s").join("wayland-0"),
            backend,
            gpu_registry,
            syncobj_registry,
            events,
            DisplayConfig::default(),
            dmabuf_formats,
            wl_senders,
            wl_receivers,
        )
        .map_err(DisplayError::msg)?;

        Ok(Arc::new(Self {
            gpu_info: resolved_info,
            inner: Mutex::new(Some(RunningSession {
                wayland,
                presenter,
                kumquat,
            })),
            video: RwLock::new(video_server),
        }))
    }

    pub fn gpu_info(&self) -> NativeGpuInfo {
        self.gpu_info.clone()
    }

    /// Attaches an owned `ANativeWindow*` handle produced by `ANativeWindow_fromSurface`.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_window(
        &self,
        native_window: u64,
        width: i32,
        height: i32,
        refresh_mhz: i32,
        scale: f32,
        phys_width_mm: i32,
        phys_height_mm: i32,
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
        running.wayland.update_configure(DisplayConfig {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            refresh_mhz: refresh_mhz.max(1_000) as u32,
            scale: if scale > 0.0 { scale } else { 1.0 },
            phys_width_mm: phys_width_mm.max(0) as u32,
            phys_height_mm: phys_height_mm.max(0) as u32,
        });
        running.wayland.set_visibility(true);
        Ok(())
    }

    pub fn update_scale(&self, scale: f32) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running
                .wayland
                .update_scale(if scale > 0.0 { scale } else { 1.0 });
        }
    }

    pub fn update_display_metrics(
        &self,
        refresh_mhz: i32,
        phys_width_mm: i32,
        phys_height_mm: i32,
    ) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.wayland.update_display_metrics(
                refresh_mhz.max(0) as u32,
                phys_width_mm.max(0) as u32,
                phys_height_mm.max(0) as u32,
            );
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
        running.wayland.set_visibility(false);
        running.presenter.detach_window();
    }

    pub fn send_input_events(&self, events: Vec<u8>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.wayland.send_input_events(events);
        }
    }

    pub fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = guard.as_ref() {
            running.wayland.set_clipboard(mime_type, data);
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
            running.wayland.send_ime_commit(
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before,
                delete_after,
            );
        }
    }

    /// Zero-copy fill directly into `MediaCodec.getInputBuffer(index)`'s native `DirectByteBuffer`.
    pub fn video_fill_input_buffer(
        &self,
        decoder_id: u64,
        mc_index: i32,
        dst: &mut [u8],
    ) -> Option<NativeVideoInputMeta> {
        let guard = self.video.read().unwrap_or_else(|e| e.into_inner());
        let srv = guard.as_ref()?;
        let srv = srv.lock().unwrap_or_else(|e| e.into_inner());
        srv.fill_input_buffer(decoder_id, mc_index, dst)
    }

    pub fn video_on_input_available(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        let guard = self.video.read().unwrap_or_else(|e| e.into_inner());
        if let Some(srv) = guard.as_ref() {
            srv.lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_input_available(decoder_id, generation, mc_index);
        }
    }

    pub fn video_on_output_available(
        &self,
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        size: i32,
        pts_us: i64,
        flags: i32,
    ) {
        let guard = self.video.read().unwrap_or_else(|e| e.into_inner());
        if let Some(srv) = guard.as_ref() {
            srv.lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_output_available(decoder_id, generation, mc_index, size, pts_us, flags);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn video_on_format_changed(
        &self,
        decoder_id: u64,
        generation: u64,
        width: i32,
        height: i32,
        crop_left: i32,
        crop_top: i32,
        crop_width: i32,
        crop_height: i32,
        color_standard: i32,
        color_transfer: i32,
        color_range: i32,
    ) {
        let guard = self.video.read().unwrap_or_else(|e| e.into_inner());
        if let Some(srv) = guard.as_ref() {
            srv.lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_format_changed(
                    decoder_id,
                    generation,
                    width,
                    height,
                    crop_left,
                    crop_top,
                    crop_width,
                    crop_height,
                    color_standard,
                    color_transfer,
                    color_range,
                );
        }
    }

    pub fn video_on_error(&self, decoder_id: u64, generation: u64, reason: String) {
        let guard = self.video.read().unwrap_or_else(|e| e.into_inner());
        if let Some(srv) = guard.as_ref() {
            srv.lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_error(decoder_id, generation, reason);
        }
    }

    pub fn shutdown(&self) {
        let video_srv = self.video.write().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(srv) = video_srv {
            srv.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
        }
        let Some(running) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let RunningSession {
            mut wayland,
            mut presenter,
            mut kumquat,
        } = running;
        // Strict teardown order: stop & drop WaylandServer first so its `Arc<VsyncPresenter>`
        // reference is released, allowing `Arc::get_mut` to join `rosetta-vsync` cleanly.
        wayland.stop();
        drop(wayland);
        if let Some(p) = Arc::get_mut(&mut presenter) {
            p.stop();
        } else {
            presenter.detach_window();
        }
        kumquat.stop();
    }
}
