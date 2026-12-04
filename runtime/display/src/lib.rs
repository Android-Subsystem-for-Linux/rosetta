//! Android host display service library: hardware EGL probe, embedded Kumquat GPU server,
//! shared memfd 2D upload pool, AChoreographer VSYNC presenter, and input forwarder.

pub mod proto;
pub mod viewport;

#[cfg(all(target_os = "android", feature = "android-display"))]
mod bridge;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod control;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod input;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod kumquat;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod kumquat_client;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod probe;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod session;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod shm;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod stream_renderer;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod vsync;

#[cfg(all(target_os = "android", feature = "android-display"))]
pub use session::{DisplayCallbacks, DisplayError, NativeDisplaySession, NativeGpuInfo};

#[cfg(all(target_os = "android", feature = "android-display"))]
uniffi::setup_scaffolding!();

#[cfg(all(target_os = "android", feature = "android-display"))]
pub(crate) fn init_android_logger() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("RosettaDisplay"),
        );
    });
}
