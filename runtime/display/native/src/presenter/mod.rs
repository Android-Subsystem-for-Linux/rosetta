//! API-level-layered Android display presenter abstracting over:
//! - Tier 1 (API 29+): `ASurfaceControl` / `ASurfaceTransaction` hardware overlay direct scanout
//! - Tier 2 (API 26–28 & >8-layer fallback): self-contained single-pass native EGL/GLES 3.2 composer

#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod ahb_2d;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod egl_api;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod egl_shader;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod formats;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod native_egl;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod surface_control;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod surface_control_api;

use crate::bridge::{
    ROSETTA_TRANSFORM_FLIP_H, ROSETTA_TRANSFORM_FLIP_H_ROT_90, ROSETTA_TRANSFORM_FLIP_V,
    ROSETTA_TRANSFORM_FLIP_V_ROT_90, ROSETTA_TRANSFORM_ROT_90, ROSETTA_TRANSFORM_ROT_180,
    ROSETTA_TRANSFORM_ROT_270,
};

#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ffi::c_void;
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ptr::NonNull;
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::sync::Arc;

#[cfg(all(target_os = "android", feature = "android-display"))]
use log::{info, warn};

#[cfg(all(target_os = "android", feature = "android-display"))]
use crate::bridge::{FrameResult, RosettaComposeLayer};

/// Minimum Android API level for `ASurfaceControl` / `ASurfaceTransaction`.
pub const SURFACE_CONTROL_MIN_API: i32 = 29;
/// Maximum number of layers submitted directly as hardware `ASurfaceControl` overlays before
/// falling back to a single-pass Tier 2 composition into an offscreen scanout `AHardwareBuffer`.
pub const MAX_HW_OVERLAY_LAYERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenterTier {
    SurfaceControl,
    NativeEgl,
}

/// Selects the runtime presentation tier given the Android API level, availability of
/// dynamically loaded `ASurfaceControl` symbols, and optional diagnostic override (`"egl"`).
pub fn resolve_presenter_tier(
    api_level: i32,
    has_surface_control_api: bool,
    override_value: Option<&str>,
) -> PresenterTier {
    if let Some(ov) = override_value
        && ov.eq_ignore_ascii_case("egl")
    {
        return PresenterTier::NativeEgl;
    }
    if api_level >= SURFACE_CONTROL_MIN_API && has_surface_control_api {
        PresenterTier::SurfaceControl
    } else {
        PresenterTier::NativeEgl
    }
}

/// Computes the 4 source texture coordinates `(u, v)` in top-down buffer UV space
/// (`0,0` = top-left of buffer, `1,1` = bottom-right) corresponding to the 4 destination
/// quad corners in order `[top-left, top-right, bottom-left, bottom-right]`, applying
/// `transform` (`ANATIVEWINDOW_TRANSFORM_*` / `ROSETTA_TRANSFORM_*`).
pub fn layer_quad_uvs(u0: f32, v0: f32, u1: f32, v1: f32, transform: u32) -> [(f32, f32); 4] {
    let dest_corners = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    let mut out = [(0.0f32, 0.0f32); 4];
    for (i, &(dx, dy)) in dest_corners.iter().enumerate() {
        let (su, sv) = dest_point_to_source_uv(transform, dx, dy);
        out[i] = (u0 + su * (u1 - u0), v0 + sv * (v1 - v0));
    }
    out
}

fn dest_point_to_source_uv(transform: u32, dx: f32, dy: f32) -> (f32, f32) {
    match transform {
        ROSETTA_TRANSFORM_FLIP_H => (1.0 - dx, dy),
        ROSETTA_TRANSFORM_FLIP_V => (dx, 1.0 - dy),
        ROSETTA_TRANSFORM_ROT_180 => (1.0 - dx, 1.0 - dy),
        ROSETTA_TRANSFORM_ROT_90 => (dy, 1.0 - dx),
        ROSETTA_TRANSFORM_FLIP_H_ROT_90 => (1.0 - dy, 1.0 - dx),
        ROSETTA_TRANSFORM_FLIP_V_ROT_90 => (dy, dx),
        ROSETTA_TRANSFORM_ROT_270 => (1.0 - dy, dx),
        _ => (dx, dy),
    }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub type FrameResultFn = Arc<dyn Fn(FrameResult) + Send + Sync>;

#[cfg(all(target_os = "android", feature = "android-display"))]
pub enum PresentOutcome {
    /// Presenter completed synchronously on the VSYNC thread with this result.
    Immediate(FrameResult),
    /// Presenter scheduled an async OS callback that will invoke `on_frame_result`.
    AsyncDispatched,
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub trait FramePresenter {
    fn tier(&self) -> PresenterTier;
    fn attach(&mut self, window: NonNull<c_void>, width: i32, height: i32) -> Result<(), String>;
    fn detach(&mut self);
    fn present(
        &mut self,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        width: i32,
        height: i32,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome;
    fn evict_handles(&mut self, handles: &[u32]);
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn create_presenter(
    ahb_2d: Arc<ahb_2d::Native2dStore>,
) -> Result<Box<dyn FramePresenter>, String> {
    let api_level = surface_control_api::device_api_level();
    let prop_override = surface_control_api::read_system_property(c"debug.rosetta.presenter");
    let env_override = std::env::var("ROSETTA_PRESENTER").ok();
    let override_str = prop_override.as_deref().or(env_override.as_deref());

    let sc_api = if api_level >= SURFACE_CONTROL_MIN_API {
        surface_control_api::SurfaceControlApi::load()
    } else {
        None
    };

    let tier = resolve_presenter_tier(api_level, sc_api.is_some(), override_str);
    match tier {
        PresenterTier::SurfaceControl => {
            if let Some(api) = sc_api {
                info!(
                    "selected display presenter: SurfaceControl hardware overlay (API {api_level})"
                );
                return Ok(Box::new(surface_control::SurfaceControlPresenter::new(
                    api, ahb_2d,
                )));
            }
            warn!(
                "SurfaceControl symbols unavailable on API {api_level}; falling back to NativeEgl"
            );
        }
        PresenterTier::NativeEgl => {
            info!(
                "selected display presenter: NativeEgl single-pass composer (API {api_level}, override={:?})",
                override_str
            );
        }
    }
    let egl = native_egl::NativeEglPresenter::new(ahb_2d)?;
    Ok(Box::new(egl))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presenter_tier_selects_by_api_level_and_override() {
        assert_eq!(
            resolve_presenter_tier(34, true, None),
            PresenterTier::SurfaceControl
        );
        assert_eq!(
            resolve_presenter_tier(29, true, None),
            PresenterTier::SurfaceControl
        );
        assert_eq!(
            resolve_presenter_tier(28, true, None),
            PresenterTier::NativeEgl
        );
        assert_eq!(
            resolve_presenter_tier(34, false, None),
            PresenterTier::NativeEgl
        );
        assert_eq!(
            resolve_presenter_tier(34, true, Some("egl")),
            PresenterTier::NativeEgl
        );
        assert_eq!(
            resolve_presenter_tier(34, true, Some("EGL")),
            PresenterTier::NativeEgl
        );
    }

    #[test]
    fn layer_quad_uvs_match_all_transforms() {
        // Identity: TL=(0,0), TR=(1,0), BL=(0,1), BR=(1,1)
        assert_eq!(
            layer_quad_uvs(0.0, 0.0, 1.0, 1.0, 0),
            [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
        );
        // Flip V: top samples bottom (v=1), bottom samples top (v=0)
        assert_eq!(
            layer_quad_uvs(0.0, 0.0, 1.0, 1.0, ROSETTA_TRANSFORM_FLIP_V),
            [(0.0, 1.0), (1.0, 1.0), (0.0, 0.0), (1.0, 0.0)]
        );
        // Rot 90 CW: dest TL (0,0) shows source BL (0,1); dest TR (1,0) shows source TL (0,0)
        assert_eq!(
            layer_quad_uvs(0.0, 0.0, 1.0, 1.0, ROSETTA_TRANSFORM_ROT_90),
            [(0.0, 1.0), (0.0, 0.0), (1.0, 1.0), (1.0, 0.0)]
        );
        // Rot 270 CW: dest TL (0,0) shows source TR (1,0); dest TR (1,0) shows source BR (1,1)
        assert_eq!(
            layer_quad_uvs(0.0, 0.0, 1.0, 1.0, ROSETTA_TRANSFORM_ROT_270),
            [(1.0, 0.0), (1.0, 1.0), (0.0, 0.0), (0.0, 1.0)]
        );
        // Sub-crop [0.25..0.75, 0.5..1.0] with Flip H
        assert_eq!(
            layer_quad_uvs(0.25, 0.5, 0.75, 1.0, ROSETTA_TRANSFORM_FLIP_H),
            [(0.75, 0.5), (0.25, 0.5), (0.75, 1.0), (0.25, 1.0)]
        );
    }
}
