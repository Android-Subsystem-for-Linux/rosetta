//! Display stack bootstrap, RAII external AHB resolver guard, and ordered teardown for `NativeDisplaySession`.

use std::ffi::c_void;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use asl_abi_kms::KmsImportExternalAhbReq;
use log::info;
use tokio::sync::mpsc;
use tokio::task;

use crate::bridge::{
    self, AslComposeLayer, DisplayBackend, ExportedColorBufferAhb, ShmFdSource, ShmUploadError,
};
use crate::exported_ahb::AndroidColorBufferAhbExporter;
use crate::imported_ahb::{AndroidImportedAhbStore, is_external_ahb_handle};
use crate::kms::{AgentBridge, InputHub, KmsDisplayConfig, KmsEvents, KmsServer};
use crate::kumquat::KumquatServer;
use crate::pixel::PixelRect;
use crate::presenter::ahb_2d::{Native2dStore, is_native_2d_handle};
use crate::presenter::formats::probe_dmabuf_formats;
use crate::probe::{self, NativeVulkanDriver};
use crate::syncobj_registry::SyncobjRegistry;
use crate::util::{MutexUnpoisonExt, RwLockUnpoisonExt};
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

    fn on_safe_area_support(&self, supported: Option<bool>) {
        let _ = self
            .0
            .send(NativeDisplayEvent::SafeAreaSupport { supported });
    }
}

/// Callback invoked by gfxstream when a guest GLES context imports an external AHB dmabuf
/// (`0xC000_xxxx`) as an `EGLImage`.
///
/// # Safety
/// `opaque` must be a valid `*const AndroidImportedAhbStore` kept alive until
/// `set_external_ahb_resolver(None, null)`.
unsafe extern "C" fn resolve_external_ahb(
    opaque: *mut c_void,
    cb_handle: u32,
    out: *mut bridge::AslExternalAhbInfo,
) -> i32 {
    if opaque.is_null() || out.is_null() || !is_external_ahb_handle(cb_handle) {
        return 0;
    }
    // SAFETY: `opaque` is owned by `ExternalAhbResolverGuard` and stays valid until unregistered.
    let store = unsafe { &*opaque.cast::<AndroidImportedAhbStore>() };
    let Some((ahb, acquire_fence, width, height, drm_fourcc)) =
        store.resolve_for_gfxstream(cb_handle)
    else {
        return 0;
    };
    // SAFETY: `out` is a valid non-null output struct pointer provided by gfxstream.
    unsafe {
        (*out).ahb = ahb.into_raw().cast();
        (*out).width = width;
        (*out).height = height;
        (*out).drm_fourcc = drm_fourcc;
        (*out).acquire_fence_fd = acquire_fence.map_or(-1, IntoRawFd::into_raw_fd);
    }
    1
}

/// Callback invoked by gfxstream when an asynchronous GPU read of an external `AHardwareBuffer`
/// (`0xC000_xxxx`) emits a native `sync_file` release fence. Takes ownership of `fence_fd`.
///
/// # Safety
/// `opaque` must be a valid `*const AndroidImportedAhbStore` kept alive until
/// `set_external_ahb_release_fence_callback(None, null)`. When `fence_fd >= 0`, it must be a valid
/// open file descriptor whose ownership is transferred to this callback.
unsafe extern "C" fn record_external_ahb_release_fence(
    opaque: *mut c_void,
    cb_handle: u32,
    fence_fd: i32,
) {
    if fence_fd < 0 {
        return;
    }
    // SAFETY: gfxstream transfers ownership of `fence_fd`; wrapping immediately prevents leaks.
    let fence = unsafe { OwnedFd::from_raw_fd(fence_fd) };
    if opaque.is_null() || !is_external_ahb_handle(cb_handle) {
        return;
    }
    // SAFETY: `opaque` is owned by `ExternalAhbResolverGuard` and stays valid until unregistered.
    let store = unsafe { &*opaque.cast::<AndroidImportedAhbStore>() };
    store.record_release_fence(cb_handle, fence);
}

/// Zero-cost RAII registration for gfxstream external AHB resolver & release-fence callbacks +
/// their leaked `Arc<AndroidImportedAhbStore>`.
pub(super) struct ExternalAhbResolverGuard(*const AndroidImportedAhbStore);

// SAFETY: Wraps a raw `Arc<AndroidImportedAhbStore>` pointer (`Send + Sync`) reclaimed once in Drop.
unsafe impl Send for ExternalAhbResolverGuard {}
// SAFETY: Exposes no shared dereference to the raw pointer.
unsafe impl Sync for ExternalAhbResolverGuard {}

impl ExternalAhbResolverGuard {
    fn register(imported_ahbs: &Arc<AndroidImportedAhbStore>) -> Self {
        let ptr = Arc::into_raw(Arc::clone(imported_ahbs));
        let opaque = ptr.cast_mut().cast();
        // SAFETY: `ptr` remains live until `Drop` unregisters both callbacks before `Arc::from_raw`.
        unsafe {
            bridge::set_external_ahb_resolver(Some(resolve_external_ahb), opaque);
            bridge::set_external_ahb_release_fence_callback(
                Some(record_external_ahb_release_fence),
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
    imported_ahbs: Arc<AndroidImportedAhbStore>,
    exported_ahbs: Arc<AndroidColorBufferAhbExporter>,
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
        if is_external_ahb_handle(cb_handle) {
            self.imported_ahbs.inc_ref(cb_handle)
        } else if is_native_2d_handle(cb_handle) {
            true
        } else {
            bridge::open_color_buffer(cb_handle)
        }
    }

    fn close_color_buffer(&self, cb_handle: u32) {
        self.presenter.evict_handle(cb_handle);
        if is_external_ahb_handle(cb_handle) {
            let _ = self.imported_ahbs.release(cb_handle, None);
        } else if is_native_2d_handle(cb_handle) {
            self.ahb_2d.destroy(cb_handle);
        } else {
            self.exported_ahbs.unregister_color_buffer(cb_handle);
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

    fn attach_ahb_producer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.imported_ahbs.attach_producer(ctrl_fd, side_fd)
    }

    fn import_external_ahb(
        &self,
        req: KmsImportExternalAhbReq,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<u32, i32> {
        self.imported_ahbs.import_external_ahb(req, acquire_fence)
    }

    fn release_external_ahb(&self, cb_handle: u32) -> Result<(), i32> {
        self.presenter.evict_handle(cb_handle);
        if self.imported_ahbs.release(cb_handle, None) {
            Ok(())
        } else {
            Err(libc::ENOENT)
        }
    }

    fn attach_ahb_consumer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.exported_ahbs.attach_consumer(ctrl_fd, side_fd)
    }

    fn export_color_buffer_ahb(
        &self,
        cb_handle: u32,
        peer_id: u64,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<ExportedColorBufferAhb, i32> {
        self.exported_ahbs
            .export_color_buffer(cb_handle, peer_id, acquire_fence)
    }
}

/// Blocking OS-thread components whose fields drop strictly in declaration order:
/// `presenter` -> `exported_ahbs` -> `kumquat` -> `resolver_guard`.
struct DisplayCore {
    presenter: Arc<VsyncPresenter>,
    exported_ahbs: Arc<AndroidColorBufferAhbExporter>,
    kumquat: KumquatServer,
    resolver_guard: ExternalAhbResolverGuard,
}

async fn drop_core_blocking(core: DisplayCore) {
    let _ = task::spawn_blocking(move || drop(core)).await;
}

/// Live display session; fields are declared in strict teardown drop order:
/// `input` -> `agent` -> `kms` -> `presenter` -> `exported_ahbs` -> `kumquat` -> `resolver_guard`.
pub(super) struct RunningSession {
    pub(super) input: RwLock<Option<InputHub>>,
    pub(super) agent: RwLock<Option<Arc<AgentBridge>>>,
    pub(super) kms: RwLock<Option<Arc<KmsServer>>>,
    pub(super) last_config: Mutex<KmsDisplayConfig>,
    pub(super) presenter: Arc<VsyncPresenter>,
    exported_ahbs: Mutex<Option<Arc<AndroidColorBufferAhbExporter>>>,
    kumquat: Mutex<Option<KumquatServer>>,
    resolver_guard: Mutex<Option<ExternalAhbResolverGuard>>,
}

impl RunningSession {
    pub(super) fn with_kms(&self, f: impl FnOnce(&KmsServer)) {
        if let Some(kms) = self.kms.read_unpoison().as_ref() {
            f(kms);
        }
    }

    pub(super) fn with_input(&self, f: impl FnOnce(&InputHub)) {
        if let Some(input) = self.input.read_unpoison().as_ref() {
            f(input);
        }
    }

    pub(super) fn with_agent(&self, f: impl FnOnce(&AgentBridge)) {
        if let Some(agent) = self.agent.read_unpoison().as_ref() {
            f(agent);
        }
    }

    /// Gracefully awaits async Tokio servers (`InputHub` -> `AgentBridge` -> `KmsServer`) before
    /// joining the blocking OS threads (`VsyncPresenter` -> `exported_ahbs` -> `KumquatServer`)
    /// and unregistering `ExternalAhbResolverGuard`.
    pub(super) async fn shutdown(&self) {
        let input = self.input.write_unpoison().take();
        if let Some(input) = input {
            input.shutdown().await;
        }
        let agent = self.agent.write_unpoison().take();
        if let Some(agent) = agent {
            agent.shutdown().await;
        }
        let kms = self.kms.write_unpoison().take();
        if let Some(kms) = kms {
            kms.shutdown().await;
        }
        let presenter = Arc::clone(&self.presenter);
        let exported_ahbs = self.exported_ahbs.lock_unpoison().take();
        let kumquat = self.kumquat.lock_unpoison().take();
        let resolver_guard = self.resolver_guard.lock_unpoison().take();
        let _ = task::spawn_blocking(move || {
            presenter.stop();
            drop(exported_ahbs);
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
    pub(super) vulkan_driver: Option<NativeVulkanDriver>,
    pub(super) events_tx: mpsc::UnboundedSender<NativeDisplayEvent>,
    pub(super) rt_handle: tokio::runtime::Handle,
}

struct BlockingCoreResult {
    resolved_info: NativeGpuInfo,
    // `backend` holds `Arc<VsyncPresenter>` and `Arc<AndroidColorBufferAhbExporter>`, so it must
    // drop BEFORE `core` if `BlockingCoreResult` is dropped on cancellation.
    backend: Arc<dyn DisplayBackend>,
    dmabuf_formats: crate::pixel::DmabufFormatSet,
    kms_receivers: crate::kms::KmsReceivers,
    core: DisplayCore,
}

fn start_blocking_core(
    dir: &std::path::Path,
    syncobj_registry: Arc<SyncobjRegistry>,
    vulkan_driver: Option<&NativeVulkanDriver>,
) -> Result<BlockingCoreResult, DisplayError> {
    let probed = probe::probe_hardware_gles32().map_err(DisplayError::msg)?;
    info!(
        "probed host GPU: vendor='{}' renderer='{}' version='{}'",
        probed.vendor, probed.renderer, probed.version
    );
    let probed_vulkan = probe::probe_hardware_vulkan(vulkan_driver).map_err(DisplayError::msg)?;

    let imported_ahbs = Arc::new(AndroidImportedAhbStore::new_android());
    let exported_ahbs = Arc::new(AndroidColorBufferAhbExporter::new_android());
    let resolver_guard = ExternalAhbResolverGuard::register(&imported_ahbs);
    let ahb_2d = Arc::new(Native2dStore::with_imported_ahbs(Arc::clone(
        &imported_ahbs,
    )));
    let (kms_senders, kms_receivers) = KmsServer::prepare_channels();
    let presenter = Arc::new(
        VsyncPresenter::start(
            Arc::clone(&ahb_2d),
            kms_senders.frame_result_sender(),
            kms_senders.vblank_notifier(),
            kms_senders.redraw_notifier(),
        )
        .map_err(DisplayError::msg)?,
    );
    let presenter_for_kumquat = Arc::downgrade(&presenter);
    let exported_for_kumquat = Arc::downgrade(&exported_ahbs);
    let kumquat = KumquatServer::start(
        dir.join("gpu"),
        syncobj_registry,
        probed_vulkan.clone(),
        Some(Arc::new(move || {
            if let Some(p) = presenter_for_kumquat.upgrade() {
                p.refresh_render_threads();
            }
        })),
        Some(Arc::new(move |res_id| {
            if let Some(exp) = exported_for_kumquat.upgrade() {
                exp.unregister_color_buffer(res_id);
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
    };

    let backend: Arc<dyn DisplayBackend> = Arc::new(AndroidDisplayBackend {
        ahb_2d,
        imported_ahbs,
        exported_ahbs: Arc::clone(&exported_ahbs),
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
            exported_ahbs,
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
        start_blocking_core(&dir_for_core, syncobj_registry, vulkan_driver.as_ref())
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
                    &preedit,
                    &commit,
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
        exported_ahbs,
        kumquat,
        resolver_guard,
    } = core;

    Ok((
        resolved_info,
        RunningSession {
            input: RwLock::new(Some(input)),
            agent: RwLock::new(Some(agent)),
            kms: RwLock::new(Some(kms)),
            last_config: Mutex::new(initial_config),
            presenter,
            exported_ahbs: Mutex::new(Some(exported_ahbs)),
            kumquat: Mutex::new(Some(kumquat)),
            resolver_guard: Mutex::new(Some(resolver_guard)),
        },
    ))
}
