//! Android display presenter abstracting over:
//! - Tier 1 (default on API 29+): `ASurfaceControl` / `ASurfaceTransaction` hardware overlay direct scanout
//! - Tier 2 (>8-layer / non-SurfaceFlinger fallback & `egl` override): single-pass native EGL/GLES 3.2 composer

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub mod ahb_2d;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod egl_shader;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub mod formats;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub mod native_egl;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub mod surface_control;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub(crate) mod surface_control_api;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod surface_control_slots;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
use std::ptr::NonNull;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
use std::sync::Arc;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
use log::info;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
use crate::bridge::{AslComposeLayer, FrameResult};
#[cfg(all(target_os = "android", feature = "android-graphics"))]
use crate::viewport::DisplayViewport;

/// Maximum number of layers submitted directly as hardware `ASurfaceControl` overlays before
/// falling back to a single-pass Tier 2 composition into an offscreen scanout `AHardwareBuffer`.
pub const MAX_HW_OVERLAY_LAYERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenterTier {
    SurfaceControl,
    NativeEgl,
}

/// Selects the runtime presentation tier, defaulting to `SurfaceControl` unless the diagnostic
/// `"egl"` override is set.
pub fn resolve_presenter_tier(override_value: Option<&str>) -> PresenterTier {
    if let Some(ov) = override_value
        && ov.eq_ignore_ascii_case("egl")
    {
        PresenterTier::NativeEgl
    } else {
        PresenterTier::SurfaceControl
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub type FrameResultFn = Arc<dyn Fn(FrameResult) + Send + Sync>;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub enum PresentOutcome {
    /// Presenter completed synchronously on the VSYNC thread with this result.
    Immediate(FrameResult),
    /// Presenter scheduled an async OS callback that will invoke `on_frame_result`.
    AsyncDispatched,
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
#[derive(Clone, Copy, Debug)]
pub struct PresentTarget {
    pub kms_width: i32,
    pub kms_height: i32,
    pub surface_width: i32,
    pub surface_height: i32,
    pub viewport: DisplayViewport,
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub trait FramePresenter {
    fn tier(&self) -> PresenterTier;
    fn needs_choreographer_pacing(&self) -> bool {
        self.tier() != PresenterTier::SurfaceControl
    }
    fn attach(
        &mut self,
        window: NonNull<ndk_sys::ANativeWindow>,
        surface_width: i32,
        surface_height: i32,
    ) -> Result<(), String>;
    fn detach(&mut self);
    fn present(
        &mut self,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        target: PresentTarget,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome;
    fn evict_handles(&mut self, handles: &[u32]);
    fn set_frame_rate(&mut self, _frame_rate_hz: f32) {}
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn create_presenter(
    ahb_2d: Arc<ahb_2d::Native2dStore>,
) -> Result<Box<dyn FramePresenter>, String> {
    let api_level = asl_ndk_compat::system::device_api_level();
    let prop_override = asl_ndk_compat::system::read_system_property(c"debug.asl.presenter");
    let env_override = std::env::var("ASL_PRESENTER").ok();
    let override_str = prop_override.as_deref().or(env_override.as_deref());

    match resolve_presenter_tier(override_str) {
        PresenterTier::SurfaceControl => {
            info!("selected display presenter: SurfaceControl hardware overlay (API {api_level})");
            Ok(Box::new(surface_control::SurfaceControlPresenter::new(
                ahb_2d,
            )))
        }
        PresenterTier::NativeEgl => {
            info!(
                "selected display presenter: NativeEgl single-pass composer (API {api_level}, override={override_str:?})"
            );
            let egl = native_egl::NativeEglPresenter::new(ahb_2d)?;
            Ok(Box::new(egl))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presenter_tier_selects_default_and_override() {
        assert_eq!(resolve_presenter_tier(None), PresenterTier::SurfaceControl);
        assert_eq!(
            resolve_presenter_tier(Some("surface_control")),
            PresenterTier::SurfaceControl
        );
        assert_eq!(
            resolve_presenter_tier(Some("egl")),
            PresenterTier::NativeEgl
        );
        assert_eq!(
            resolve_presenter_tier(Some("EGL")),
            PresenterTier::NativeEgl
        );
    }
}
