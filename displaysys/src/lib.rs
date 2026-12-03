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

/// Converts an Android `android.view.Surface` JNI object into an owned `ANativeWindow*`.
///
/// # Safety
/// Invoked strictly by the Android JVM with valid `JNIEnv*` and `Surface` jobject references.
#[cfg(all(target_os = "android", feature = "android-display"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_com_github_rosetta_displaysys_NativeDisplaySurface_nativeFromSurface(
    env: *mut libc::c_void,
    _class: *mut libc::c_void,
    surface: *mut libc::c_void,
) -> i64 {
    if env.is_null() || surface.is_null() {
        return 0;
    }
    // SAFETY: `env` and `surface` are valid JNI handles passed by the JVM for this call.
    let window = unsafe { ndk_sys::ANativeWindow_fromSurface(env.cast(), surface.cast()) };
    window as usize as i64
}
