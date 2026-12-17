//! Host hardware video decode subsystem: NDK `AImageReader` zero-copy frame acquisition,
//! shared `VideoFrameStore` handle lifecycle, and `<socketDir>/video` `SOCK_SEQPACKET` server
//! paired with Kotlin's async `MediaCodec` controller.

#[cfg(unix)]
pub mod bridge;
#[cfg(unix)]
pub mod nv12_fd;
#[cfg(unix)]
pub mod protocol;

#[cfg(all(target_os = "android", feature = "android-display"))]
mod conn;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod image_reader;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod instance;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod server;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub mod store;
