//! UniFFI-exported `NativeDisplaySession` orchestrating hardware EGL/Vulkan probes, Kumquat GPU
//! server, Tokio async `VideoServer`, virtual DRM/KMS server (`<dir>/kms`), evdev `InputHub`
//! (`<dir>/input`), guest `AgentBridge` (`<dir>/s/agent`), and `AChoreographer` VSYNC presenter.

use std::ffi::c_void;
use std::os::fd::IntoRawFd;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, RwLock};

use log::info;
use ndk::native_window::NativeWindow;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task;

use crate::bridge::{self, DisplayBackend, RosettaComposeLayer, ShmSource, ShmUploadError};
use crate::gpu_registry::GpuRegistry;
use crate::kms::{AgentBridge, InputHub, KmsDisplayConfig, KmsEvents, KmsServer};
use crate::kumquat::KumquatServer;
use crate::pixel::PixelRect;
use crate::presenter::ahb_2d::{Native2dStore, is_native_2d_handle};
use crate::presenter::formats::probe_dmabuf_formats;
use crate::probe;
use crate::syncobj_registry::SyncobjRegistry;
use crate::video::bridge::{NativeVideoCommand, VideoCommandBridge};
use crate::video::protocol::NativeVideoCodecCap;
use crate::video::server::{NativeVideoInputMeta, VideoServer};
use crate::video::store::{VideoFrameStore, is_video_frame_handle};
use crate::vsync::{PendingScene, VsyncPresenter};

pub use crate::probe::NativeVulkanDriver;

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
pub struct NativeDisplayConfig {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub scale: f32,
    pub phys_width_mm: i32,
    pub phys_height_mm: i32,
}

impl NativeDisplayConfig {
    fn to_kms_config(&self) -> KmsDisplayConfig {
        let def = KmsDisplayConfig::default();
        KmsDisplayConfig {
            width: if self.width > 0 {
                self.width as u32
            } else {
                def.width
            },
            height: if self.height > 0 {
                self.height as u32
            } else {
                def.height
            },
            refresh_mhz: if self.refresh_mhz >= 1_000 {
                self.refresh_mhz as u32
            } else {
                def.refresh_mhz
            },
            scale: if self.scale > 0.0 {
                self.scale
            } else {
                def.scale
            },
            phys_width_mm: if self.phys_width_mm > 0 {
                self.phys_width_mm as u32
            } else {
                def.phys_width_mm
            },
            phys_height_mm: if self.phys_height_mm > 0 {
                self.phys_height_mm as u32
            } else {
                def.phys_height_mm
            },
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
    KmsActive {
        active: bool,
    },
    SurfacePresented {
        presented: bool,
    },
    Clipboard {
        mime_type: String,
        data: Vec<u8>,
    },
    ImeState {
        active: bool,
        cursor_x: i32,
        cursor_y: i32,
        width: i32,
        height: i32,
        content_purpose: i32,
        content_hint: i32,
    },
    IdleInhibit {
        inhibited: bool,
    },
    ManualImeToggle {
        show: bool,
    },
}

struct KmsEventChannel(mpsc::UnboundedSender<NativeDisplayEvent>);

impl KmsEvents for KmsEventChannel {
    fn on_ready(&self, ready: bool) {
        let _ = self.0.send(NativeDisplayEvent::Ready { ready });
    }

    fn on_kms_active(&self, active: bool) {
        let _ = self.0.send(NativeDisplayEvent::KmsActive { active });
    }

    fn on_surface_presented(&self, presented: bool) {
        let _ = self
            .0
            .send(NativeDisplayEvent::SurfacePresented { presented });
    }

    fn on_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let _ = self
            .0
            .send(NativeDisplayEvent::Clipboard { mime_type, data });
    }

    fn on_ime_state(
        &self,
        active: bool,
        cursor_x: i32,
        cursor_y: i32,
        width: i32,
        height: i32,
        content_purpose: i32,
        content_hint: i32,
    ) {
        let _ = self.0.send(NativeDisplayEvent::ImeState {
            active,
            cursor_x,
            cursor_y,
            width,
            height,
            content_purpose,
            content_hint,
        });
    }

    fn on_idle_inhibit(&self, inhibited: bool) {
        let _ = self.0.send(NativeDisplayEvent::IdleInhibit { inhibited });
    }

    fn on_manual_ime_toggle(&self, show: bool) {
        let _ = self.0.send(NativeDisplayEvent::ManualImeToggle { show });
    }
}

/// Callback invoked by gfxstream when a guest GLES context imports a hardware-decoded `v4l2`
/// video dmabuf (`0xC000_xxxx`) as an `EGLImage`.
///
/// # Safety
/// `opaque` must be a valid `*const VideoFrameStore` kept alive until `set_external_ahb_resolver(None, null)`.
unsafe extern "C" fn resolve_external_video_ahb(
    opaque: *mut c_void,
    cb_handle: u32,
    out: *mut bridge::RosettaExternalAhbInfo,
) -> i32 {
    if opaque.is_null() || out.is_null() || !is_video_frame_handle(cb_handle) {
        return 0;
    }
    // SAFETY: `opaque` is an owned `Arc::into_raw` pointer released only after `KumquatServer::stop`.
    let store = unsafe { &*opaque.cast::<VideoFrameStore>() };
    let Some((ahb, acquire_fence, width, height, drm_fourcc)) =
        store.resolve_for_gfxstream(cb_handle)
    else {
        return 0;
    };
    // SAFETY: `out` is a valid non-null output struct pointer provided by gfxstream.
    unsafe {
        (*out).ahb = ahb.into_raw();
        (*out).width = width;
        (*out).height = height;
        (*out).drm_fourcc = drm_fourcc;
        (*out).acquire_fence_fd = acquire_fence.map_or(-1, IntoRawFd::into_raw_fd);
    }
    1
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

    fn request_vblank(&self) {
        self.presenter.request_vblank();
    }
}

struct RunningSession {
    socket_dir: PathBuf,
    kms: RwLock<Option<Arc<KmsServer>>>,
    input: RwLock<Option<InputHub>>,
    agent: RwLock<Option<Arc<AgentBridge>>>,
    last_config: Mutex<KmsDisplayConfig>,
    presenter: Arc<VsyncPresenter>,
    kumquat: Mutex<Option<KumquatServer>>,
    resolver_owner: Mutex<Option<usize>>,
}

impl RunningSession {
    fn with_kms(&self, f: impl FnOnce(&KmsServer)) {
        let guard = self
            .kms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(kms) = guard.as_ref() {
            f(kms);
        }
    }

    fn with_input(&self, f: impl FnOnce(&InputHub)) {
        let guard = self
            .input
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(input) = guard.as_ref() {
            f(input);
        }
    }

    fn with_agent(&self, f: impl FnOnce(&AgentBridge)) {
        let guard = self
            .agent
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(agent) = guard.as_ref() {
            f(agent);
        }
    }

    fn stop_blocking(&self) {
        // Strict teardown order: stop KMS/Input/Agent first so all frame references and channels
        // release before stopping VSYNC, Kumquat, and finally unregistering the external AHB resolver.
        if let Some(kms) = self
            .kms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            kms.stop();
        }
        if let Some(input) = self
            .input
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            input.stop();
        }
        if let Some(agent) = self
            .agent
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            agent.stop();
        }
        self.presenter.stop();
        if let Some(mut kq) = self
            .kumquat
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            kq.stop();
        }
        // SAFETY: Clearing the resolver with `None` and null pointer is always valid.
        unsafe { bridge::set_external_ahb_resolver(None, std::ptr::null_mut()) };
        if let Some(raw_ptr) = self
            .resolver_owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            // SAFETY: Reclaims the single `Arc::into_raw` reference registered during startup.
            unsafe { drop(Arc::from_raw(raw_ptr as *const VideoFrameStore)) };
        }
    }
}

struct DisplayStackConfig {
    dir: PathBuf,
    initial_config: KmsDisplayConfig,
    gpu_registry: Arc<GpuRegistry>,
    syncobj_registry: Arc<SyncobjRegistry>,
    video_frames: Arc<VideoFrameStore>,
    video_decode_supported: bool,
    vulkan_driver: Option<NativeVulkanDriver>,
    events_tx: mpsc::UnboundedSender<NativeDisplayEvent>,
    rt_handle: tokio::runtime::Handle,
}

fn start_display_stack(
    cfg: DisplayStackConfig,
) -> Result<(NativeGpuInfo, RunningSession), DisplayError> {
    let DisplayStackConfig {
        dir,
        initial_config,
        gpu_registry,
        syncobj_registry,
        video_frames,
        video_decode_supported,
        vulkan_driver,
        events_tx,
        rt_handle,
    } = cfg;
    let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
    info!(
        "probed host GPU: vendor='{}' renderer='{}' version='{}'",
        probed.vendor, probed.renderer, probed.version
    );
    let probed_vulkan =
        probe::probe_hardware_vulkan(vulkan_driver.as_ref()).map_err(DisplayError::msg)?;

    let resolver_ptr = Arc::into_raw(Arc::clone(&video_frames));
    // SAFETY: `resolver_ptr` stays alive via `RunningSession::resolver_owner` until cleared on teardown.
    unsafe {
        bridge::set_external_ahb_resolver(
            Some(resolve_external_video_ahb),
            resolver_ptr.cast_mut().cast(),
        );
    }

    let kumquat = match KumquatServer::start(
        dir.join("gpu"),
        Arc::clone(&gpu_registry),
        Arc::clone(&syncobj_registry),
        probed_vulkan.clone(),
        video_decode_supported,
    ) {
        Ok(k) => k,
        Err(err) => {
            // SAFETY: Clearing the resolver before reclaiming `resolver_ptr`.
            unsafe { bridge::set_external_ahb_resolver(None, std::ptr::null_mut()) };
            // SAFETY: Reclaiming resolver Arc on startup error.
            unsafe { drop(Arc::from_raw(resolver_ptr)) };
            return Err(DisplayError::msg(err));
        }
    };
    let gpu_info = kumquat.gpu_info().clone();
    let resolved_info = NativeGpuInfo {
        vendor: if !probed.vendor.is_empty() {
            probed.vendor
        } else {
            gpu_info.vendor
        },
        renderer: if !probed.renderer.is_empty() {
            probed.renderer
        } else {
            gpu_info.renderer
        },
        version: if !probed.version.is_empty() {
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
    let (kms_senders, kms_receivers) = KmsServer::prepare_channels();
    let raw_frame_result = kms_senders.frame_result_sender();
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
    let presenter = match VsyncPresenter::start(
        Arc::clone(&ahb_2d),
        wrapped_frame_result,
        kms_senders.vblank_notifier(),
        kms_senders.redraw_notifier(),
    ) {
        Ok(p) => Arc::new(p),
        Err(err) => {
            cleanup_failed_stack(kumquat, resolver_ptr);
            return Err(DisplayError::msg(err));
        }
    };

    let backend: Arc<dyn DisplayBackend> = Arc::new(AndroidDisplayBackend {
        ahb_2d,
        video_frames,
        presenter: Arc::clone(&presenter),
    });
    let dmabuf_formats = probe_dmabuf_formats();
    let events: Arc<dyn KmsEvents> = Arc::new(KmsEventChannel(events_tx));

    let (touch_w_mm, touch_h_mm) = initial_config.touch_geometry_mm();
    let kms = Arc::new(
        KmsServer::start(
            dir.join("kms"),
            backend,
            Arc::clone(&events),
            initial_config.clone(),
            &dmabuf_formats,
            kms_receivers,
            &rt_handle,
        )
        .map_err(DisplayError::msg)?,
    );

    let kms_for_agent = Arc::clone(&kms);
    let agent = Arc::new(
        AgentBridge::start(
            dir.join("s").join("agent"),
            events,
            Arc::new(move |active| {
                kms_for_agent.set_output_manager_active(active);
            }),
            &rt_handle,
        )
        .map_err(DisplayError::msg)?,
    );
    agent.set_display_config(
        initial_config.width,
        initial_config.height,
        initial_config.refresh_mhz,
        initial_config.scale,
    );
    let agent_for_ime = Arc::clone(&agent);
    let input = InputHub::start(
        dir.join("input"),
        Arc::new(
            move |preedit, commit, clear_preedit, del_before, del_after| {
                agent_for_ime.send_ime_commit(
                    preedit,
                    commit,
                    clear_preedit,
                    del_before,
                    del_after,
                );
            },
        ),
        &rt_handle,
    )
    .map_err(DisplayError::msg)?;
    input.update_geometry_mm(touch_w_mm, touch_h_mm);

    Ok((
        resolved_info,
        RunningSession {
            socket_dir: dir,
            kms: RwLock::new(Some(kms)),
            input: RwLock::new(Some(input)),
            agent: RwLock::new(Some(agent)),
            last_config: Mutex::new(initial_config),
            presenter,
            kumquat: Mutex::new(Some(kumquat)),
            resolver_owner: Mutex::new(Some(resolver_ptr as usize)),
        },
    ))
}

fn cleanup_failed_stack(mut kumquat: KumquatServer, resolver_ptr: *const VideoFrameStore) {
    kumquat.stop();
    // SAFETY: Clearing the resolver before reclaiming `resolver_ptr`.
    unsafe { bridge::set_external_ahb_resolver(None, std::ptr::null_mut()) };
    // SAFETY: Reclaiming resolver Arc after stopping Kumquat on startup error.
    unsafe { drop(Arc::from_raw(resolver_ptr)) };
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
        initial_config: NativeDisplayConfig,
        video_caps: Vec<NativeVideoCodecCap>,
        vulkan_driver: Option<NativeVulkanDriver>,
    ) -> Result<Arc<Self>, DisplayError> {
        crate::init_android_logger();

        let dir = PathBuf::from(&socket_dir);
        std::fs::create_dir_all(&dir).map_err(|e| {
            DisplayError::msg(format!("create display socket dir {socket_dir}: {e}"))
        })?;

        let gpu_registry = Arc::new(GpuRegistry::new());
        let syncobj_registry = Arc::new(SyncobjRegistry::new());
        let video_frames = Arc::new(VideoFrameStore::new(Arc::clone(&gpu_registry)));
        let video_bridge = Arc::new(VideoCommandBridge::new());
        let video_server = if !video_caps.is_empty() {
            match VideoServer::start(
                dir.join("video"),
                video_caps,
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

        let rt_handle = tokio::runtime::Handle::current();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let initial_kms_config = initial_config.to_kms_config();
        let stack_result = task::spawn_blocking(move || {
            start_display_stack(DisplayStackConfig {
                dir,
                initial_config: initial_kms_config,
                gpu_registry,
                syncobj_registry,
                video_frames,
                video_decode_supported,
                vulkan_driver,
                events_tx,
                rt_handle,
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

    /// Suspends until the KMS server or guest agent emits the next event, or returns `None` after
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
        let cfg = KmsDisplayConfig {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            refresh_mhz: refresh_mhz.max(1_000) as u32,
            scale: if scale > 0.0 { scale } else { 1.0 },
            phys_width_mm: phys_width_mm.max(0) as u32,
            phys_height_mm: phys_height_mm.max(0) as u32,
        };
        let (touch_w_mm, touch_h_mm) = cfg.touch_geometry_mm();
        {
            let mut last = running
                .last_config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *last = cfg.clone();
        }
        running.with_kms(|kms| kms.update_configure(cfg.clone(), true));
        running.with_agent(|agent| {
            agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
        });
        running.with_input(|input| input.update_geometry_mm(touch_w_mm, touch_h_mm));
        Ok(())
    }

    pub fn update_scale(&self, scale: f32) {
        if let Some(running) = self.running() {
            let resolved = if scale > 0.0 { scale } else { 1.0 };
            let cfg = {
                let mut last = running
                    .last_config
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                last.scale = resolved;
                last.clone()
            };
            running.with_kms(|kms| {
                kms.update_scale(resolved);
            });
            running.with_agent(|agent| {
                agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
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
            let rmhz = refresh_mhz.max(0) as u32;
            let w_mm = phys_width_mm.max(0) as u32;
            let h_mm = phys_height_mm.max(0) as u32;
            let updated_cfg = {
                let mut last = running
                    .last_config
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let refresh_changed = rmhz >= 1_000 && last.refresh_mhz != rmhz;
                if refresh_changed {
                    last.refresh_mhz = rmhz;
                }
                if w_mm > 0 {
                    last.phys_width_mm = w_mm;
                }
                if h_mm > 0 {
                    last.phys_height_mm = h_mm;
                }
                refresh_changed.then(|| last.clone())
            };
            running.with_kms(|kms| kms.update_display_metrics(rmhz, w_mm, h_mm));
            if let Some(cfg) = updated_cfg {
                running.with_agent(|agent| {
                    agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
                });
            }
            running.with_input(|input| input.update_geometry_mm(w_mm, h_mm));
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
        running.with_kms(|kms| kms.set_attached(false));
        running.presenter.detach_window_async().await;
    }

    /// Opens a direct `SOCK_SEQPACKET` channel FD for `:app`'s native `GameActivity` input engine.
    pub fn open_input_channel(&self) -> Result<i32, DisplayError> {
        let Some(running) = self.running() else {
            return Err(DisplayError::msg("display session is closed"));
        };
        let guard = running
            .input
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(input) = guard.as_ref() else {
            return Err(DisplayError::msg("display input hub is stopped"));
        };
        let fd = input.open_channel().map_err(DisplayError::msg)?;
        Ok(fd.into_raw_fd())
    }

    /// Publishes physical safe-area insets (cutout / system gesture bars) into `<dir>/s/safe-insets.env`
    /// so guest desktop session scripts can adapt shell chrome without reducing DRM scanout resolution.
    pub fn update_safe_insets(&self, top_px: i32, bottom_px: i32, left_px: i32, right_px: i32) {
        let Some(running) = self.running() else {
            return;
        };
        let dir = running.socket_dir.join("s");
        let _ = std::fs::create_dir_all(&dir);
        let top = top_px.max(0);
        let bottom = bottom_px.max(0);
        let left = left_px.max(0);
        let right = right_px.max(0);
        let mut content = format!(
            "ASL_DISPLAY_SAFE_TOP_PX={top}\n\
             ASL_DISPLAY_SAFE_BOTTOM_PX={bottom}\n\
             ASL_DISPLAY_SAFE_LEFT_PX={left}\n\
             ASL_DISPLAY_SAFE_RIGHT_PX={right}\n"
        );
        if let Some(tz) = host_timezone_id() {
            content.push_str(&format!("ASL_HOST_TZ='{tz}'\n"));
        }
        let tmp = dir.join(".safe-insets.env.tmp");
        let dst = dir.join("safe-insets.env");
        if std::fs::write(&tmp, content).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }

    pub async fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let Some(agent) = self.running().and_then(|r| {
            r.agent
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }) else {
            return;
        };
        agent.set_clipboard(mime_type, data).await;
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

fn host_timezone_id() -> Option<String> {
    let raw = crate::presenter::surface_control_api::read_system_property(c"persist.sys.timezone")?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b':'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}
