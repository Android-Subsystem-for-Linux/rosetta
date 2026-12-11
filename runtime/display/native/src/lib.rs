//! Android host display service library: hardware EGL probe, embedded Kumquat GPU server,
//! pure-Rust Wayland server (Smithay `wayland_frontend` + `calloop`), and `AChoreographer` VSYNC presenter.

pub mod bridge;
#[cfg(unix)]
pub mod gpu_registry;
pub mod pixel;
pub mod presenter;
#[cfg(unix)]
pub mod syncobj_registry;
#[cfg(unix)]
pub mod video;
pub mod viewport;
#[cfg(unix)]
pub mod wayland;

#[cfg(all(target_os = "android", feature = "android-display"))]
mod kumquat;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod kumquat_client;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod kumquat_sync;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod probe;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod session;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod stream_renderer;
#[cfg(all(target_os = "android", feature = "android-display"))]
mod vsync;

#[cfg(all(target_os = "android", feature = "android-display"))]
pub use session::{
    DisplayError, NativeDisplayEvent, NativeDisplaySession, NativeFontSlice, NativeGpuInfo,
    NativeVulkanDriver,
};
#[cfg(all(target_os = "android", feature = "android-display"))]
pub use video::bridge::NativeVideoCommand;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub use video::protocol::NativeVideoCodecCap;
#[cfg(all(target_os = "android", feature = "android-display"))]
pub use video::server::NativeVideoInputMeta;

#[global_allocator]
static GLOBAL_ALLOCATOR: rosetta_mimalloc::MiMalloc = rosetta_mimalloc::MiMalloc;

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
