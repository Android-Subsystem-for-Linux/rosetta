//! UniFFI-exported `NativeGraphicsSession` orchestrating hardware EGL/Vulkan probes, Kumquat GPU
//! server, virtual DRM/KMS server (`<dir>/kms`), evdev `InputHub` (`<dir>/input`), guest
//! `AgentBridge` (`<dir>/s/agent`), cross-process AHB import/export, and `AChoreographer` VSYNC
//! presenter.

mod stack;

use std::os::fd::IntoRawFd;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, RwLock};

use ndk::native_window::NativeWindow;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::kms::{INPUT_DEV_TOUCH, KmsDisplayConfig};
use crate::syncobj_registry::SyncobjRegistry;
use crate::util::{MutexUnpoisonExt, RwLockUnpoisonExt};

pub use crate::probe::NativeVulkanDriver;

use self::stack::{GraphicsStackConfig, RunningSession, start_graphics_stack};

pub(super) struct SessionDisplayState {
    pub(super) config: KmsDisplayConfig,
    pub(super) is_external: bool,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum GraphicsError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl GraphicsError {
    pub(super) fn msg(reason: impl Into<String>) -> Self {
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
}

#[derive(Clone, Debug, uniffi::Enum)]
pub enum NativeGraphicsEvent {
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
        has_cursor_rect: bool,
        cursor_x: f32,
        cursor_y: f32,
        width: f32,
        height: f32,
        content_purpose: i32,
    },
    IdleInhibit {
        inhibited: bool,
    },
    ManualImeToggle {
        show: bool,
    },
    ImeInsetsReserved {
        reserved: bool,
    },
}

#[derive(uniffi::Object)]
pub struct NativeGraphicsSession {
    gpu_info: NativeGpuInfo,
    inner: RwLock<Option<Arc<RunningSession>>>,
    graphics_events: AsyncMutex<mpsc::UnboundedReceiver<NativeGraphicsEvent>>,
}

impl NativeGraphicsSession {
    fn running(&self) -> Option<Arc<RunningSession>> {
        self.inner.read_unpoison().as_ref().cloned()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl NativeGraphicsSession {
    #[uniffi::constructor]
    pub async fn open(
        socket_dir: String,
        initial_config: NativeDisplayConfig,
        vulkan_driver: Option<NativeVulkanDriver>,
    ) -> Result<Arc<Self>, GraphicsError> {
        crate::init_android_logger();

        let dir = PathBuf::from(&socket_dir);
        std::fs::create_dir_all(&dir).map_err(|e| {
            GraphicsError::msg(format!("create graphics socket dir {socket_dir}: {e}"))
        })?;
        write_host_env(&dir.join("s"))?;

        let syncobj_registry = Arc::new(SyncobjRegistry::new());
        let rt_handle = tokio::runtime::Handle::current();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let initial_kms_config = initial_config.to_kms_config();
        let (resolved_info, running) = start_graphics_stack(GraphicsStackConfig {
            dir,
            initial_config: initial_kms_config,
            syncobj_registry,
            vulkan_driver,
            events_tx,
            rt_handle,
        })
        .await?;

        Ok(Arc::new(Self {
            gpu_info: resolved_info,
            inner: RwLock::new(Some(Arc::new(running))),
            graphics_events: AsyncMutex::new(events_rx),
        }))
    }

    pub fn gpu_info(&self) -> NativeGpuInfo {
        self.gpu_info.clone()
    }

    /// Suspends until the KMS server or guest agent emits the next event, or returns `None` after
    /// shutdown drains all pending events.
    pub async fn next_graphics_event(&self) -> Option<NativeGraphicsEvent> {
        self.graphics_events.lock().await.recv().await
    }

    /// Attaches an owned `ANativeWindow*` handle produced by `ANativeWindow_fromSurface`,
    /// decoupling presentation surface dimensions from guest virtual KMS dimensions.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_window(
        &self,
        native_window: u64,
        surface_width: i32,
        surface_height: i32,
        kms_width: i32,
        kms_height: i32,
        refresh_mhz: i32,
        scale: f32,
        phys_width_mm: i32,
        phys_height_mm: i32,
        is_external: bool,
    ) -> Result<(), GraphicsError> {
        let window =
            NonNull::new(native_window as usize as *mut ndk_sys::ANativeWindow).map(|ptr| {
                // SAFETY: `native_window` is an owned +1 `ANativeWindow*` from `ANativeWindow_fromSurface`.
                unsafe { NativeWindow::from_ptr(ptr) }
            });
        if surface_width <= 0 || surface_height <= 0 {
            return Err(GraphicsError::msg(format!(
                "attach_window invalid surface dimensions {surface_width}x{surface_height}"
            )));
        }
        if kms_width <= 0 || kms_height <= 0 {
            return Err(GraphicsError::msg(format!(
                "attach_window invalid KMS dimensions {kms_width}x{kms_height}"
            )));
        }
        let Some(running) = self.running() else {
            return Err(GraphicsError::msg("graphics session is closed"));
        };
        let resolved_refresh_mhz = refresh_mhz.max(1_000) as u32;
        running
            .presenter
            .attach_window_async(
                window,
                surface_width,
                surface_height,
                resolved_refresh_mhz,
                is_external,
            )
            .await
            .map_err(GraphicsError::msg)?;
        let cfg = KmsDisplayConfig {
            width: kms_width as u32,
            height: kms_height as u32,
            refresh_mhz: resolved_refresh_mhz,
            scale: if scale > 0.0 && scale.is_finite() {
                scale
            } else {
                1.0
            },
            phys_width_mm: phys_width_mm.max(0) as u32,
            phys_height_mm: phys_height_mm.max(0) as u32,
        };
        let (touch_w_mm, touch_h_mm) = cfg.touch_geometry_mm();
        {
            let mut last = running.last_config.lock_unpoison();
            last.config = cfg.clone();
            last.is_external = is_external;
        }
        running.with_kms(|kms| kms.update_configure(cfg.clone(), true));
        running.with_agent(|agent| {
            agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
        });
        if !is_external {
            running.with_input(|input| {
                input.update_geometry_mm(INPUT_DEV_TOUCH, touch_w_mm, touch_h_mm);
            });
        }
        Ok(())
    }

    /// Reconfigures guest KMS mode, scale, refresh rate, and physical dimensions in place without
    /// tearing down or recreating `AslRoot`.
    pub fn configure_display(
        &self,
        kms_width: i32,
        kms_height: i32,
        refresh_mhz: i32,
        scale: f32,
        phys_width_mm: i32,
        phys_height_mm: i32,
    ) -> Result<(), GraphicsError> {
        if kms_width <= 0 || kms_height <= 0 {
            return Err(GraphicsError::msg(format!(
                "configure_display invalid KMS dimensions {kms_width}x{kms_height}"
            )));
        }
        let Some(running) = self.running() else {
            return Err(GraphicsError::msg("graphics session is closed"));
        };
        let resolved_refresh_mhz = refresh_mhz.max(1_000) as u32;
        let cfg = KmsDisplayConfig {
            width: kms_width as u32,
            height: kms_height as u32,
            refresh_mhz: resolved_refresh_mhz,
            scale: if scale > 0.0 && scale.is_finite() {
                scale
            } else {
                1.0
            },
            phys_width_mm: phys_width_mm.max(0) as u32,
            phys_height_mm: phys_height_mm.max(0) as u32,
        };
        let (touch_w_mm, touch_h_mm) = cfg.touch_geometry_mm();
        let is_external = {
            let mut last = running.last_config.lock_unpoison();
            last.config = cfg.clone();
            last.is_external
        };
        running.presenter.set_refresh_rate(cfg.refresh_mhz);
        running.with_kms(|kms| kms.configure_display(cfg.clone()));
        running.with_agent(|agent| {
            agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
        });
        if !is_external {
            running.with_input(|input| {
                input.update_geometry_mm(INPUT_DEV_TOUCH, touch_w_mm, touch_h_mm);
            });
        }
        Ok(())
    }

    pub fn update_scale(&self, scale: f32) {
        if let Some(running) = self.running() {
            let resolved = if scale > 0.0 && scale.is_finite() {
                scale
            } else {
                1.0
            };
            let cfg = {
                let mut last = running.last_config.lock_unpoison();
                last.config.scale = resolved;
                last.config.clone()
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
            let (updated_cfg, is_external) = {
                let mut last = running.last_config.lock_unpoison();
                let refresh_changed = rmhz >= 1_000 && last.config.refresh_mhz != rmhz;
                if refresh_changed {
                    last.config.refresh_mhz = rmhz;
                }
                if w_mm > 0 {
                    last.config.phys_width_mm = w_mm;
                }
                if h_mm > 0 {
                    last.config.phys_height_mm = h_mm;
                }
                (
                    refresh_changed.then(|| last.config.clone()),
                    last.is_external,
                )
            };
            running.with_kms(|kms| kms.update_display_metrics(rmhz, w_mm, h_mm));
            if let Some(cfg) = updated_cfg {
                running.presenter.set_refresh_rate(cfg.refresh_mhz);
                running.with_agent(|agent| {
                    agent.set_display_config(cfg.width, cfg.height, cfg.refresh_mhz, cfg.scale);
                });
            }
            if !is_external {
                running.with_input(|input| {
                    input.update_geometry_mm(INPUT_DEV_TOUCH, w_mm, h_mm);
                });
            }
        }
    }

    pub fn set_viewport(&self, zoom: f32, pan_x: f32, pan_y: f32) {
        if let Some(running) = self.running() {
            running.presenter.set_viewport(zoom, pan_x, pan_y);
        }
    }

    pub fn set_ime_occlusion(&self, bottom_fraction: f32) {
        if let Some(running) = self.running() {
            running.with_agent(|agent| agent.set_ime_occlusion(bottom_fraction));
        }
    }

    /// Asynchronously detaches the active `ANativeWindow` on `asl-vsync`.
    pub async fn detach_window(&self) {
        let Some(running) = self.running() else {
            return;
        };
        running.last_config.lock_unpoison().is_external = false;
        running.with_kms(|kms| kms.set_attached(false));
        running.presenter.detach_window_async().await;
    }

    /// Opens a direct `SOCK_SEQPACKET` channel FD for the display client's native `GameActivity` input engine.
    pub fn open_input_channel(&self) -> Result<i32, GraphicsError> {
        let Some(running) = self.running() else {
            return Err(GraphicsError::msg("graphics session is closed"));
        };
        let guard = running.input.read_unpoison();
        let Some(input) = guard.as_ref() else {
            return Err(GraphicsError::msg("graphics input hub is stopped"));
        };
        let fd = input.open_channel().map_err(GraphicsError::msg)?;
        Ok(fd.into_raw_fd())
    }

    /// Forwards the surface-pixel physical cutout safe area (zeroed in AVOID mode)
    /// to guest agents, which keep desktop shells and maximized windows out of it while the DRM
    /// scanout keeps the full surface resolution.
    pub fn update_safe_area(&self, top_px: i32, bottom_px: i32, left_px: i32, right_px: i32) {
        if let Some(running) = self.running() {
            let px = |v: i32| v.max(0) as u32;
            running.with_agent(|agent| {
                agent.set_safe_area(px(top_px), px(bottom_px), px(left_px), px(right_px));
            });
        }
    }

    pub async fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let Some(agent) = self.running().and_then(|r| r.agent.read_unpoison().clone()) else {
            return;
        };
        agent.set_clipboard(mime_type, data).await;
    }

    pub async fn shutdown(&self) {
        let running = self.inner.write_unpoison().take();
        if let Some(running) = running {
            running.shutdown().await;
        }
    }
}

/// Writes `<dir>/host.env` (guest `/mnt/asl/run/graphics/host.env`), sourced once by
/// `asl-desktop-session` to inherit host session facts such as the Android time zone.
fn write_host_env(dir: &std::path::Path) -> Result<(), GraphicsError> {
    let io_err = |what: &str, e: std::io::Error| {
        GraphicsError::msg(format!("{what} {}: {e}", dir.display()))
    };
    std::fs::create_dir_all(dir).map_err(|e| io_err("create", e))?;
    let content = host_timezone_id().map_or_else(String::new, |tz| format!("ASL_HOST_TZ='{tz}'\n"));
    let tmp = dir.join(".host.env.tmp");
    std::fs::write(&tmp, content).map_err(|e| io_err("write host.env in", e))?;
    std::fs::rename(&tmp, dir.join("host.env")).map_err(|e| io_err("publish host.env in", e))
}

fn host_timezone_id() -> Option<String> {
    let raw = asl_ndk_compat::system::read_system_property(c"persist.sys.timezone")?;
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
