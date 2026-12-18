//! Display stack bootstrap, RAII external AHB resolver guard, and ordered teardown for `NativeDisplaySession`.

use std::ffi::c_void;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use log::info;
use tokio::sync::mpsc;
use tokio::task;

use crate::bridge::{self, AslComposeLayer, DisplayBackend, ShmFdSource, ShmUploadError};
use crate::kms::{AgentBridge, InputHub, KmsDisplayConfig, KmsEvents, KmsServer};
use crate::kumquat::KumquatServer;
use crate::pixel::PixelRect;
use crate::presenter::ahb_2d::{Native2dStore, is_native_2d_handle};
use crate::presenter::formats::probe_dmabuf_formats;
use crate::probe::{self, NativeVulkanDriver};
use crate::syncobj_registry::SyncobjRegistry;
use crate::video::store::{VideoFrameStore, is_video_frame_handle};
use crate::vsync::{PendingScene, VsyncPresenter};

use super::{DisplayError, NativeDisplayEvent, NativeGpuInfo};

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
        has_cursor_rect: bool,
        cursor_x: f32,
        cursor_y: f32,
        width: f32,
        height: f32,
        content_purpose: i32,
        content_hint: i32,
    ) {
        let _ = self.0.send(NativeDisplayEvent::ImeState {
            active,
            has_cursor_rect,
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

    fn on_ime_insets_reserved(&self, reserved: bool) {
        let _ = self
            .0
            .send(NativeDisplayEvent::ImeInsetsReserved { reserved });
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
    out: *mut bridge::AslExternalAhbInfo,
) -> i32 {
    if opaque.is_null() || out.is_null() || !is_video_frame_handle(cb_handle) {
        return 0;
    }
    // SAFETY: `opaque` is owned by `ExternalAhbResolverGuard` and stays valid until unregistered.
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

/// Callback invoked by gfxstream when an asynchronous GPU read of an external video
/// `AHardwareBuffer` (`0xC000_xxxx`) emits a native `sync_file` release fence.
/// Takes ownership of `fence_fd`.
///
/// # Safety
/// `opaque` must be a valid `*const VideoFrameStore` kept alive until
/// `set_external_ahb_release_fence_callback(None, null)`. When `fence_fd >= 0`, it must be a valid
/// open file descriptor whose ownership is transferred to this callback.
unsafe extern "C" fn record_external_video_release_fence(
    opaque: *mut c_void,
    cb_handle: u32,
    fence_fd: i32,
) {
    if fence_fd < 0 {
        return;
    }
    // SAFETY: gfxstream transfers ownership of `fence_fd`; wrapping immediately prevents leaks.
    let fence = unsafe { OwnedFd::from_raw_fd(fence_fd) };
    if opaque.is_null() || !is_video_frame_handle(cb_handle) {
        return;
    }
    // SAFETY: `opaque` is owned by `ExternalAhbResolverGuard` and stays valid until unregistered.
    let store = unsafe { &*opaque.cast::<VideoFrameStore>() };
    store.record_release_fence(cb_handle, fence);
}

/// Zero-cost RAII registration for gfxstream external AHB resolver & release-fence callbacks +
/// their leaked `Arc<VideoFrameStore>`.
pub(super) struct ExternalAhbResolverGuard(*const VideoFrameStore);

// SAFETY: Wraps a raw `Arc<VideoFrameStore>` pointer (`VideoFrameStore: Send + Sync`) reclaimed once in Drop.
unsafe impl Send for ExternalAhbResolverGuard {}
// SAFETY: Exposes no shared dereference to the raw pointer.
unsafe impl Sync for ExternalAhbResolverGuard {}

impl ExternalAhbResolverGuard {
    fn register(video_frames: &Arc<VideoFrameStore>) -> Self {
        let ptr = Arc::into_raw(Arc::clone(video_frames));
        let opaque = ptr.cast_mut().cast();
        // SAFETY: `ptr` remains live until `Drop` unregisters both callbacks before `Arc::from_raw`.
        unsafe {
            bridge::set_external_ahb_resolver(Some(resolve_external_video_ahb), opaque);
            bridge::set_external_ahb_release_fence_callback(
                Some(record_external_video_release_fence),
                opaque,
            );
        }
        Self(ptr)
    }
}

impl Drop for ExternalAhbResolverGuard {
    fn drop(&mut self) {
        // SAFETY: Clearing both C++ callbacks synchronizes under `gExternalAhbMutex` before
        // reclaiming the sole `Arc::into_raw` reference created in `register`.
        unsafe {
            bridge::set_external_ahb_resolver(None, std::ptr::null_mut());
            bridge::set_external_ahb_release_fence_callback(None, std::ptr::null_mut());
            drop(Arc::from_raw(self.0));
        }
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
        source: ShmFdSource<'_>,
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

    fn submit_scene(&self, seq: u64, layers: Vec<AslComposeLayer>) {
        self.presenter.submit_scene(PendingScene {
            frame_seq: seq,
            layers,
        });
    }

    fn request_vblank(&self) {
        self.presenter.request_vblank();
    }
}

/// Blocking OS-thread components whose fields drop strictly in declaration order:
/// `presenter` -> `kumquat` -> `resolver_guard`.
struct DisplayCore {
    presenter: Arc<VsyncPresenter>,
    kumquat: KumquatServer,
    resolver_guard: ExternalAhbResolverGuard,
}

async fn drop_core_blocking(core: DisplayCore) {
    let _ = task::spawn_blocking(move || drop(core)).await;
}

/// Live display session; fields are declared in strict teardown drop order:
/// `input` -> `agent` -> `kms` -> `presenter` -> `kumquat` -> `resolver_guard`.
pub(super) struct RunningSession {
    pub(super) socket_dir: PathBuf,
    pub(super) input: RwLock<Option<InputHub>>,
    pub(super) agent: RwLock<Option<Arc<AgentBridge>>>,
    pub(super) kms: RwLock<Option<Arc<KmsServer>>>,
    pub(super) last_config: Mutex<KmsDisplayConfig>,
    pub(super) presenter: Arc<VsyncPresenter>,
    kumquat: Mutex<Option<KumquatServer>>,
    resolver_guard: Mutex<Option<ExternalAhbResolverGuard>>,
}

impl RunningSession {
    pub(super) fn with_kms(&self, f: impl FnOnce(&KmsServer)) {
        let guard = self
            .kms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(kms) = guard.as_ref() {
            f(kms);
        }
    }

    pub(super) fn with_input(&self, f: impl FnOnce(&InputHub)) {
        let guard = self
            .input
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(input) = guard.as_ref() {
            f(input);
        }
    }

    pub(super) fn with_agent(&self, f: impl FnOnce(&AgentBridge)) {
        let guard = self
            .agent
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(agent) = guard.as_ref() {
            f(agent);
        }
    }

    /// Gracefully awaits async Tokio servers (`InputHub` -> `AgentBridge` -> `KmsServer`) before
    /// joining the blocking OS threads (`VsyncPresenter` -> `KumquatServer`) and unregistering
    /// `ExternalAhbResolverGuard`.
    pub(super) async fn shutdown(&self) {
        let input = self
            .input
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(input) = input {
            input.shutdown().await;
        }
        let agent = self
            .agent
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(agent) = agent {
            agent.shutdown().await;
        }
        let kms = self
            .kms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(kms) = kms {
            kms.shutdown().await;
        }
        let presenter = Arc::clone(&self.presenter);
        let kumquat = self
            .kumquat
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let resolver_guard = self
            .resolver_guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let _ = task::spawn_blocking(move || {
            presenter.stop();
            drop(kumquat);
            drop(resolver_guard);
        })
        .await;
    }
}

pub(super) struct DisplayStackConfig {
    pub(super) dir: PathBuf,
    pub(super) initial_config: KmsDisplayConfig,
    pub(super) syncobj_registry: Arc<SyncobjRegistry>,
    pub(super) video_frames: Arc<VideoFrameStore>,
    pub(super) video_decode_supported: bool,
    pub(super) vulkan_driver: Option<NativeVulkanDriver>,
    pub(super) events_tx: mpsc::UnboundedSender<NativeDisplayEvent>,
    pub(super) rt_handle: tokio::runtime::Handle,
}

struct BlockingCoreResult {
    resolved_info: NativeGpuInfo,
    // `backend` holds an `Arc<VsyncPresenter>` and must drop BEFORE `core` so `presenter` stops
    // before `kumquat` and `resolver_guard` if `BlockingCoreResult` is dropped on cancellation.
    backend: Arc<dyn DisplayBackend>,
    dmabuf_formats: crate::pixel::DmabufFormatSet,
    kms_receivers: crate::kms::KmsReceivers,
    core: DisplayCore,
}

fn start_blocking_core(
    dir: &std::path::Path,
    syncobj_registry: Arc<SyncobjRegistry>,
    video_frames: Arc<VideoFrameStore>,
    video_decode_supported: bool,
    vulkan_driver: Option<&NativeVulkanDriver>,
) -> Result<BlockingCoreResult, DisplayError> {
    let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
    info!(
        "probed host GPU: vendor='{}' renderer='{}' version='{}'",
        probed.vendor, probed.renderer, probed.version
    );
    let probed_vulkan = probe::probe_hardware_vulkan(vulkan_driver).map_err(DisplayError::msg)?;

    let resolver_guard = ExternalAhbResolverGuard::register(&video_frames);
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
                    && let Ok(dup_fence) = rustix::io::fcntl_dupfd_cloexec(fence, 0)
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
            kms_senders.vblank_notifier(),
            kms_senders.redraw_notifier(),
        )
        .map_err(DisplayError::msg)?,
    );
    let presenter_for_kumquat = Arc::downgrade(&presenter);
    let kumquat = KumquatServer::start(
        dir.join("gpu"),
        syncobj_registry,
        probed_vulkan.clone(),
        video_decode_supported,
        Some(Arc::new(move || {
            if let Some(p) = presenter_for_kumquat.upgrade() {
                p.refresh_render_threads();
            }
        })),
    )
    .map_err(DisplayError::msg)?;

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

    let backend: Arc<dyn DisplayBackend> = Arc::new(AndroidDisplayBackend {
        ahb_2d,
        video_frames,
        presenter: Arc::clone(&presenter),
    });
    let dmabuf_formats = probe_dmabuf_formats();

    Ok(BlockingCoreResult {
        resolved_info,
        backend,
        dmabuf_formats,
        kms_receivers,
        core: DisplayCore {
            presenter,
            kumquat,
            resolver_guard,
        },
    })
}

pub(super) async fn start_display_stack(
    cfg: DisplayStackConfig,
) -> Result<(NativeGpuInfo, RunningSession), DisplayError> {
    let DisplayStackConfig {
        dir,
        initial_config,
        syncobj_registry,
        video_frames,
        video_decode_supported,
        vulkan_driver,
        events_tx,
        rt_handle,
    } = cfg;

    let dir_for_core = dir.clone();
    let BlockingCoreResult {
        resolved_info,
        backend,
        dmabuf_formats,
        kms_receivers,
        core,
    } = task::spawn_blocking(move || {
        start_blocking_core(
            &dir_for_core,
            syncobj_registry,
            video_frames,
            video_decode_supported,
            vulkan_driver.as_ref(),
        )
    })
    .await
    .map_err(|e| DisplayError::msg(format!("display startup task failed: {e}")))??;

    let events: Arc<dyn KmsEvents> = Arc::new(KmsEventChannel(events_tx));
    let (touch_w_mm, touch_h_mm) = initial_config.touch_geometry_mm();

    let kms = match KmsServer::start(
        dir.join("kms"),
        backend,
        Arc::clone(&events),
        initial_config.clone(),
        &dmabuf_formats,
        kms_receivers,
        &rt_handle,
    ) {
        Ok(srv) => Arc::new(srv),
        Err(err) => {
            drop_core_blocking(core).await;
            return Err(DisplayError::msg(err));
        }
    };

    let kms_for_agent = Arc::clone(&kms);
    let agent = match AgentBridge::start(
        dir.join("s").join("agent"),
        events,
        Arc::new(move |active| {
            kms_for_agent.set_output_manager_active(active);
        }),
        &rt_handle,
    ) {
        Ok(srv) => Arc::new(srv),
        Err(err) => {
            kms.shutdown().await;
            drop(kms);
            drop_core_blocking(core).await;
            return Err(DisplayError::msg(err));
        }
    };
    agent.set_display_config(
        initial_config.width,
        initial_config.height,
        initial_config.refresh_mhz,
        initial_config.scale,
    );

    let agent_for_ime = Arc::clone(&agent);
    let presenter_for_input = Arc::downgrade(&core.presenter);
    let input = match InputHub::start(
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
        Some(Arc::new(move || {
            if let Some(p) = presenter_for_input.upgrade() {
                p.notify_input_activity();
            }
        })),
        &rt_handle,
    ) {
        Ok(hub) => hub,
        Err(err) => {
            agent.shutdown().await;
            drop(agent);
            kms.shutdown().await;
            drop(kms);
            drop_core_blocking(core).await;
            return Err(DisplayError::msg(err));
        }
    };
    input.update_geometry_mm(touch_w_mm, touch_h_mm);

    let DisplayCore {
        presenter,
        kumquat,
        resolver_guard,
    } = core;

    Ok((
        resolved_info,
        RunningSession {
            socket_dir: dir,
            input: RwLock::new(Some(input)),
            agent: RwLock::new(Some(agent)),
            kms: RwLock::new(Some(kms)),
            last_config: Mutex::new(initial_config),
            presenter,
            kumquat: Mutex::new(Some(kumquat)),
            resolver_guard: Mutex::new(Some(resolver_guard)),
        },
    ))
}
