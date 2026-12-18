//! UniFFI-exported `NativeDisplaySession` orchestrating hardware EGL/Vulkan probes, Kumquat GPU
//! server, Tokio async `VideoServer`, virtual DRM/KMS server (`<dir>/kms`), evdev `InputHub`
//! (`<dir>/input`), guest `AgentBridge` (`<dir>/s/agent`), and `AChoreographer` VSYNC presenter.

mod stack;

use std::os::fd::IntoRawFd;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, RwLock};

use ndk::native_window::NativeWindow;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::kms::KmsDisplayConfig;
use crate::syncobj_registry::SyncobjRegistry;
use crate::video::bridge::{NativeVideoCommand, VideoCommandBridge};
use crate::video::protocol::NativeVideoCodecCap;
use crate::video::server::{NativeVideoInputMeta, VideoServer};
use crate::video::store::VideoFrameStore;

pub use crate::probe::NativeVulkanDriver;

use self::stack::{DisplayStackConfig, RunningSession, start_display_stack};

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum DisplayError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl DisplayError {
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
        has_cursor_rect: bool,
        cursor_x: f32,
        cursor_y: f32,
        width: f32,
        height: f32,
        content_purpose: i32,
        content_hint: i32,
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
pub struct NativeDisplaySession {
    gpu_info: NativeGpuInfo,
    // Ordered so an implicit Drop closes video before dropping `RunningSession`.
    video: RwLock<Option<Arc<VideoServer>>>,
    video_bridge: Arc<VideoCommandBridge>,
    inner: RwLock<Option<Arc<RunningSession>>>,
    display_events: AsyncMutex<mpsc::UnboundedReceiver<NativeDisplayEvent>>,
}

impl Drop for NativeDisplaySession {
    fn drop(&mut self) {
        self.video_bridge.close();
    }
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

        let syncobj_registry = Arc::new(SyncobjRegistry::new());
        let video_frames = Arc::new(VideoFrameStore::new());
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
        let stack_result = start_display_stack(DisplayStackConfig {
            dir,
            initial_config: initial_kms_config,
            syncobj_registry,
            video_frames,
            video_decode_supported,
            vulkan_driver,
            events_tx,
            rt_handle,
        })
        .await;

        let (resolved_info, running) = match stack_result {
            Ok(pair) => pair,
            Err(err) => {
                // Close bridge before shutting down `VideoServer` so any pending client RPCs fail
                // immediately instead of blocking forever before `VideoDecoderHost` has started.
                video_bridge.close();
                if let Some(srv) = video_server {
                    srv.shutdown().await;
                }
                return Err(err);
            }
        };

        Ok(Arc::new(Self {
            gpu_info: resolved_info,
            video: RwLock::new(video_server),
            video_bridge,
            inner: RwLock::new(Some(Arc::new(running))),
            display_events: AsyncMutex::new(events_rx),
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
        let resolved_refresh_mhz = refresh_mhz.max(1_000) as u32;
        running
            .presenter
            .attach_window_async(window, width, height, resolved_refresh_mhz)
            .await
            .map_err(DisplayError::msg)?;
        let cfg = KmsDisplayConfig {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            refresh_mhz: resolved_refresh_mhz,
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
                running.presenter.set_refresh_rate(cfg.refresh_mhz);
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
            running.shutdown().await;
        }
    }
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
