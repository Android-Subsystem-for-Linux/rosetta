//! UniFFI-exported `NativeDisplaySession` orchestrating hardware EGL/Vulkan probes, Kumquat GPU
//! server, Tokio async `VideoServer`, pure-Rust `WaylandServer`, and `AChoreographer` VSYNC
//! presenter via coroutine-friendly async streams and methods.

use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, RwLock};

use log::info;
use ndk::native_window::NativeWindow;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task;

use crate::bridge::{self, DisplayBackend, RosettaComposeLayer, ShmSource, ShmUploadError};
use crate::gpu_registry::GpuRegistry;
use crate::kumquat::KumquatServer;
use crate::pixel::PixelRect;
use crate::presenter::ahb_2d::{Native2dStore, is_native_2d_handle};
use crate::presenter::formats::probe_dmabuf_formats;
use crate::probe;
use crate::syncobj_registry::SyncobjRegistry;
use crate::video::bridge::{NativeVideoCommand, VideoCommandBridge};
use crate::video::protocol::CodecCap;
use crate::video::server::{NativeVideoCodecCap, NativeVideoInputMeta, VideoServer};
use crate::video::store::{VideoFrameStore, is_video_frame_handle};
use crate::vsync::{PendingScene, VsyncPresenter};
use crate::wayland::{
    DisplayConfig, TitlebarFontConfig, TitlebarFontSource, WaylandEvents, WaylandServer,
};

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeFontSlice {
    pub path: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeVulkanDriver {
    pub driver_path: String,
    pub hook_lib_dir: String,
}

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

#[derive(Clone, Debug, uniffi::Enum)]
pub enum NativeDisplayEvent {
    Ready {
        ready: bool,
    },
    ActiveWindows {
        count: i32,
    },
    Clipboard {
        mime_type: String,
        data: Vec<u8>,
    },
    PointerLock {
        locked: bool,
    },
    ImeState {
        active: bool,
        cursor_x: i32,
        cursor_y: i32,
        width: i32,
        height: i32,
    },
    IdleInhibit {
        inhibited: bool,
    },
}

struct WaylandEventChannel(mpsc::UnboundedSender<NativeDisplayEvent>);

impl WaylandEvents for WaylandEventChannel {
    fn on_ready(&self, ready: bool) {
        let _ = self.0.send(NativeDisplayEvent::Ready { ready });
    }

    fn on_active_windows(&self, count: i32) {
        let _ = self.0.send(NativeDisplayEvent::ActiveWindows { count });
    }

    fn on_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let _ = self
            .0
            .send(NativeDisplayEvent::Clipboard { mime_type, data });
    }

    fn on_pointer_lock(&self, locked: bool) {
        let _ = self.0.send(NativeDisplayEvent::PointerLock { locked });
    }

    fn on_ime_state(&self, active: bool, x: i32, y: i32, width: i32, height: i32) {
        let _ = self.0.send(NativeDisplayEvent::ImeState {
            active,
            cursor_x: x,
            cursor_y: y,
            width,
            height,
        });
    }

    fn on_idle_inhibit(&self, inhibited: bool) {
        let _ = self.0.send(NativeDisplayEvent::IdleInhibit { inhibited });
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

    fn upload_2d_buffer(
        &self,
        cb_handle: u32,
        rect: PixelRect,
        source: ShmSource<'_>,
    ) -> Result<(), ShmUploadError> {
        self.ahb_2d.upload(cb_handle, rect, source)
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
    wayland: RwLock<Option<WaylandServer>>,
    presenter: Arc<VsyncPresenter>,
    kumquat: Mutex<Option<KumquatServer>>,
}

impl RunningSession {
    fn with_wayland(&self, f: impl FnOnce(&WaylandServer)) {
        let guard = self
            .wayland
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(wayland) = guard.as_ref() {
            f(wayland);
        }
    }

    fn stop_blocking(&self) {
        // Strict teardown order: stop & drop WaylandServer first so its `Arc<VsyncPresenter>`
        // and `WaylandEventChannel` references are released before stopping VSYNC and Kumquat.
        let wayland = self
            .wayland
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut wl) = wayland {
            wl.stop();
            drop(wl);
        }
        self.presenter.stop();
        let kumquat = self
            .kumquat
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut kq) = kumquat {
            kq.stop();
        }
    }
}

struct DisplayStackConfig {
    dir: PathBuf,
    gpu_registry: Arc<GpuRegistry>,
    syncobj_registry: Arc<SyncobjRegistry>,
    video_frames: Arc<VideoFrameStore>,
    video_decode_supported: bool,
    titlebar_fonts: TitlebarFontConfig,
    vulkan_driver: Option<probe::CustomVulkanDriver>,
    events_tx: mpsc::UnboundedSender<NativeDisplayEvent>,
}

fn start_display_stack(
    cfg: DisplayStackConfig,
) -> Result<(NativeGpuInfo, RunningSession), DisplayError> {
    let DisplayStackConfig {
        dir,
        gpu_registry,
        syncobj_registry,
        video_frames,
        video_decode_supported,
        titlebar_fonts,
        vulkan_driver,
        events_tx,
    } = cfg;
    let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
    info!(
        "probed host GPU: vendor='{}' renderer='{}' version='{}'",
        probed.vendor, probed.renderer, probed.version
    );
    let probed_vulkan =
        probe::probe_hardware_vulkan(vulkan_driver.as_ref()).map_err(DisplayError::msg)?;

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
            .map_or_default(|v| v.device_name.clone()),
        vulkan_version: probed_vulkan
            .as_ref()
            .map_or_default(|v| v.api_version_string.clone()),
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
    let events: Arc<dyn WaylandEvents> = Arc::new(WaylandEventChannel(events_tx));
    let wayland = WaylandServer::start_with_channels(
        dir.join("s").join("wayland-0"),
        backend,
        gpu_registry,
        syncobj_registry,
        events,
        DisplayConfig::default(),
        dmabuf_formats,
        titlebar_fonts,
        wl_senders,
        wl_receivers,
    )
    .map_err(DisplayError::msg)?;

    Ok((
        resolved_info,
        RunningSession {
            wayland: RwLock::new(Some(wayland)),
            presenter,
            kumquat: Mutex::new(Some(kumquat)),
        },
    ))
}

#[derive(uniffi::Object)]
pub struct NativeDisplaySession {
    gpu_info: NativeGpuInfo,
    inner: RwLock<Option<Arc<RunningSession>>>,
    display_events: AsyncMutex<mpsc::UnboundedReceiver<NativeDisplayEvent>>,
    video_bridge: Arc<VideoCommandBridge>,
    video: RwLock<Option<Arc<VideoServer>>>,
}

impl NativeDisplaySession {
    fn running(&self) -> Option<Arc<RunningSession>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .cloned()
    }

    fn video_server(&self) -> Option<Arc<VideoServer>> {
        self.video
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .cloned()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl NativeDisplaySession {
    #[uniffi::constructor]
    pub async fn open(
        socket_dir: String,
        video_caps: Vec<NativeVideoCodecCap>,
        titlebar_fonts: Vec<NativeFontSlice>,
        vulkan_driver: Option<NativeVulkanDriver>,
    ) -> Result<Arc<Self>, DisplayError> {
        crate::init_android_logger();

        let mut font_iter = titlebar_fonts
            .into_iter()
            .map(|f| TitlebarFontSource::FileSlice {
                path: PathBuf::from(f.path),
                offset: f.offset,
                length: f.length,
            });
        let font_config = TitlebarFontConfig {
            primary: font_iter.next(),
            fallback: font_iter.next(),
        };

        let dir = PathBuf::from(&socket_dir);
        std::fs::create_dir_all(&dir).map_err(|e| {
            DisplayError::msg(format!("create display socket dir {socket_dir}: {e}"))
        })?;

        let gpu_registry = Arc::new(GpuRegistry::new());
        let syncobj_registry = Arc::new(SyncobjRegistry::new());
        let video_frames = Arc::new(VideoFrameStore::new(Arc::clone(&gpu_registry)));
        let video_bridge = Arc::new(VideoCommandBridge::new());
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
            match VideoServer::start(
                dir.join("video"),
                codec_caps,
                Arc::clone(&video_frames),
                Arc::clone(&video_bridge),
            ) {
                Ok(srv) => Some(Arc::new(srv)),
                Err(err) => {
                    log::warn!("VideoServer disabled: {err}");
                    None
                }
            }
        } else {
            None
        };
        let video_decode_supported = video_server.is_some();
        if !video_decode_supported {
            video_bridge.close();
        }

        let custom_vulkan = vulkan_driver.map(|d| probe::CustomVulkanDriver {
            driver_path: d.driver_path,
            hook_lib_dir: d.hook_lib_dir,
        });
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let stack_result = task::spawn_blocking(move || {
            start_display_stack(DisplayStackConfig {
                dir,
                gpu_registry,
                syncobj_registry,
                video_frames,
                video_decode_supported,
                titlebar_fonts: font_config,
                vulkan_driver: custom_vulkan,
                events_tx,
            })
        })
        .await
        .map_err(|e| DisplayError::msg(format!("display startup task failed: {e}")))?;

        let (resolved_info, running) = match stack_result {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(srv) = video_server {
                    srv.shutdown().await;
                }
                video_bridge.close();
                return Err(err);
            }
        };

        Ok(Arc::new(Self {
            gpu_info: resolved_info,
            inner: RwLock::new(Some(Arc::new(running))),
            display_events: AsyncMutex::new(events_rx),
            video_bridge,
            video: RwLock::new(video_server),
        }))
    }

    pub fn gpu_info(&self) -> NativeGpuInfo {
        self.gpu_info.clone()
    }

    /// Suspends until the Wayland compositor emits the next event, or returns `None` after
    /// shutdown drains all pending events.
    pub async fn next_display_event(&self) -> Option<NativeDisplayEvent> {
        self.display_events.lock().await.recv().await
    }

    /// Suspends until `VideoServer` dispatches the next decoder command, or returns `None` when
    /// video decoding is disabled or the session shuts down.
    pub async fn next_video_command(&self) -> Option<NativeVideoCommand> {
        self.video_bridge.next().await
    }

    /// Completes a synchronous `Create` / `Flush` / `Destroy` command from `next_video_command()`.
    pub fn video_complete_command(&self, request_id: u64, error: Option<String>) {
        self.video_bridge.complete(request_id, error);
    }

    /// Signals that the Kotlin `VideoDecoderHost` coroutine has exited, unblocking any waiting
    /// Rust video command requests immediately.
    pub fn video_host_closed(&self) {
        self.video_bridge.close();
    }

    /// Attaches an owned `ANativeWindow*` handle produced by `ANativeWindow_fromSurface`.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_window(
        &self,
        native_window: u64,
        width: i32,
        height: i32,
        refresh_mhz: i32,
        scale: f32,
        phys_width_mm: i32,
        phys_height_mm: i32,
    ) -> Result<(), DisplayError> {
        let window =
            NonNull::new(native_window as usize as *mut ndk_sys::ANativeWindow).map(|ptr| {
                // SAFETY: `native_window` is an owned +1 `ANativeWindow*` from `ANativeWindow_fromSurface`.
                unsafe { NativeWindow::from_ptr(ptr) }
            });
        let Some(running) = self.running() else {
            return Err(DisplayError::msg("display session is closed"));
        };
        running
            .presenter
            .attach_window_async(window, width, height)
            .await
            .map_err(DisplayError::msg)?;
        running.with_wayland(|wayland| {
            wayland.update_configure(DisplayConfig {
                width: width.max(1) as u32,
                height: height.max(1) as u32,
                refresh_mhz: refresh_mhz.max(1_000) as u32,
                scale: if scale > 0.0 { scale } else { 1.0 },
                phys_width_mm: phys_width_mm.max(0) as u32,
                phys_height_mm: phys_height_mm.max(0) as u32,
            });
            wayland.set_visibility(true);
        });
        Ok(())
    }

    pub fn update_scale(&self, scale: f32) {
        if let Some(running) = self.running() {
            running.with_wayland(|wayland| {
                wayland.update_scale(if scale > 0.0 { scale } else { 1.0 });
            });
        }
    }

    pub fn update_display_metrics(
        &self,
        refresh_mhz: i32,
        phys_width_mm: i32,
        phys_height_mm: i32,
    ) {
        if let Some(running) = self.running() {
            running.with_wayland(|wayland| {
                wayland.update_display_metrics(
                    refresh_mhz.max(0) as u32,
                    phys_width_mm.max(0) as u32,
                    phys_height_mm.max(0) as u32,
                );
            });
        }
    }

    pub fn set_viewport(&self, zoom: f32, pan_x: f32, pan_y: f32) {
        if let Some(running) = self.running() {
            running.presenter.set_viewport(zoom, pan_x, pan_y);
        }
    }

    /// Asynchronously detaches the active `ANativeWindow` on `rosetta-vsync`.
    pub async fn detach_window(&self) {
        let Some(running) = self.running() else {
            return;
        };
        running.with_wayland(|wayland| wayland.set_visibility(false));
        running.presenter.detach_window_async().await;
    }

    pub fn send_input_events(&self, events: Vec<u8>) {
        if let Some(running) = self.running() {
            running.with_wayland(|wayland| wayland.send_input_events(events));
        }
    }

    pub fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        if let Some(running) = self.running() {
            running.with_wayland(|wayland| wayland.set_clipboard(mime_type, data));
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
        if let Some(running) = self.running() {
            running.with_wayland(|wayland| {
                wayland.send_ime_commit(
                    preedit_text,
                    commit_text,
                    clear_preedit,
                    delete_before,
                    delete_after,
                );
            });
        }
    }

    /// Zero-copy fill directly into `MediaCodec.getInputBuffer(index)`'s native `DirectByteBuffer`.
    pub fn video_fill_input_buffer(
        &self,
        decoder_id: u64,
        mc_index: i32,
        dst: &mut [u8],
    ) -> Option<NativeVideoInputMeta> {
        let srv = self.video_server()?;
        srv.fill_input_buffer(decoder_id, mc_index, dst)
    }

    pub fn video_on_input_available(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.video_server() {
            srv.on_input_available(decoder_id, generation, mc_index);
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
        if let Some(srv) = self.video_server() {
            srv.on_output_available(decoder_id, generation, mc_index, size, pts_us, flags);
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
        if let Some(srv) = self.video_server() {
            srv.on_format_changed(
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

    #[allow(clippy::needless_pass_by_value)] // UniFFI exported signature
    pub fn video_on_error(&self, decoder_id: u64, generation: u64, reason: String) {
        if let Some(srv) = self.video_server() {
            srv.on_error(decoder_id, generation, &reason);
        }
    }

    pub fn video_on_feed_input_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.video_server() {
            srv.on_feed_input_failed(decoder_id, generation, mc_index);
        }
    }

    pub fn video_on_release_output_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.video_server() {
            srv.on_release_output_failed(decoder_id, generation, mc_index);
        }
    }

    pub async fn shutdown(&self) {
        let video_srv = self
            .video
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(srv) = video_srv {
            srv.shutdown().await;
        }
        self.video_bridge.close();

        let running = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(running) = running {
            let _ = task::spawn_blocking(move || running.stop_blocking()).await;
        }
    }
}
