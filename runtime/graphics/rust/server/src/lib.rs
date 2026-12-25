//! Android host graphics service library: hardware EGL/Vulkan probe, embedded Kumquat GPU server,
//! virtual DRM/KMS server (`<dir>/kms`), evdev input hub (`<dir>/input`), guest agent bridge
//! (`<dir>/s/agent`), cross-process AHB import/export stores, and `AChoreographer` VSYNC presenter.

pub mod adpf;
pub mod bridge;
#[cfg(unix)]
pub mod exported_ahb;
#[cfg(unix)]
pub mod imported_ahb;
#[cfg(unix)]
pub mod kms;
pub mod pixel;
pub mod presenter;
#[cfg(unix)]
pub mod syncobj_registry;
#[cfg(all(test, unix))]
pub(crate) mod test_ahb_transport;
#[cfg(unix)]
pub(crate) mod util;
pub mod viewport;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod kumquat;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod kumquat_client;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod kumquat_sync;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod probe;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod session;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod stream_renderer;
#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod vsync;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub use session::{
    GraphicsError, NativeDisplayConfig, NativeGpuInfo, NativeGraphicsEvent, NativeGraphicsSession,
    NativeVulkanDriver,
};

#[cfg(all(target_os = "android", feature = "android-graphics"))]
uniffi::setup_scaffolding!();

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub(crate) fn init_android_logger() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("AslGraphics"),
        );
    });
}
