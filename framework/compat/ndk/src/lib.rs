//! Shared runtime compatibility layer for Android post-API-29 and private NDK symbols.
//!
//! All symbols above `minSdk = 29` or outside the public NDK surface are resolved lazily via
//! `dlopen`/`dlsym` so consumer shared libraries retain zero post-API-29 ELF imports and degrade
//! cleanly on older Android releases.

#[cfg(target_os = "android")]
mod dl;

#[cfg(target_os = "android")]
pub mod adpf;
pub mod ahb;
#[cfg(target_os = "android")]
pub mod surface_control;
#[cfg(target_os = "android")]
pub mod system;
