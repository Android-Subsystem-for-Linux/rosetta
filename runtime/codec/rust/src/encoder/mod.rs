//! Pure-Rust Android NDK `AMediaCodec` hardware video encoder subsystem (`/dev/video33`).
//!
//! Each active encoder instance owns a dedicated GLES3 + input worker thread (`EglBlitter` +
//! `AMediaCodec_createInputSurface`) so idle `CodecService` holds zero EGL VRAM and a stalled
//! container cannot block other containers.

#[cfg(target_os = "android")]
pub mod cpu_blit;
pub mod format;
#[cfg(target_os = "android")]
pub mod gl_worker;
#[cfg(target_os = "android")]
pub mod instance;
#[cfg(target_os = "android")]
pub mod ndk_codec;
#[cfg(target_os = "android")]
mod output;
