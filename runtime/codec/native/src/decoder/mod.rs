//! Hardware video decoder subsystem (`/dev/video32`): coroutine command bridge to Kotlin's
//! `VideoDecoderHost`, `asl_media::MediaImageReader` wrapper, and per-decoder state machine.

pub mod bridge;
#[cfg(target_os = "android")]
pub mod instance;
#[cfg(target_os = "android")]
pub mod reader;
