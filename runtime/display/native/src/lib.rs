//! Android host display service library: hardware EGL/Vulkan probe, embedded Kumquat GPU server,
//! virtual DRM/KMS server (`<dir>/kms`), evdev input hub (`<dir>/input`), guest agent bridge
//! (`<dir>/s/agent`), hardware video decoder server, and `AChoreographer` VSYNC presenter.

pub mod bridge;
#[cfg(unix)]
pub mod gpu_registry;
#[cfg(unix)]
pub mod kms;
pub mod libyuv;
pub mod pixel;
pub mod presenter;
#[cfg(unix)]
pub(crate) mod seqpacket;
#[cfg(unix)]
pub mod syncobj_registry;
#[cfg(unix)]
pub mod video;
pub mod viewport;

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
    DisplayError, NativeDisplayEvent, NativeDisplaySession, NativeGpuInfo, NativeVulkanDriver,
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
