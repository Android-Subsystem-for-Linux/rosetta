//! Shared Android NDK compatibility and binding layer:
//! - API 29 `ASurfaceControl` / `ASurfaceTransaction` and `EGL` / `GLES2` bindings generated from
//!   NDK sysroot headers via `bindgen` (uncovered by `ndk-sys 0.6`).
//! - Post-API-29 and private NDK symbols resolved lazily via `dlopen`/`dlsym` so consumer shared
//!   libraries retain zero post-API-29 ELF imports and degrade cleanly on older Android releases.

#[cfg(target_os = "android")]
mod dl;

pub mod adpf;
pub mod ahb;
#[cfg(target_os = "android")]
pub mod egl;
#[cfg(target_os = "android")]
pub mod surface_control;
#[cfg(target_os = "android")]
pub mod sync_file;
#[cfg(target_os = "android")]
pub mod system;
