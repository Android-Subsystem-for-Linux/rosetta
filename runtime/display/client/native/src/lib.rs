//! Native Jetpack `GameActivity` display client input & `GameTextInput` IME runtime.

pub mod engine;
pub mod evdev;
pub mod gesture;
pub mod ime;
pub mod multitouch;
pub mod pointer;
pub mod types;

#[cfg(feature = "android-client-runtime")]
pub mod android_runtime;

#[cfg(feature = "android-client-runtime")]
pub mod bridge;

#[cfg(feature = "android-client-runtime")]
pub use android_runtime::android_main;

#[cfg(feature = "android-client-runtime")]
pub use bridge::NativeDisplayClient;

#[cfg(feature = "android-client-runtime")]
uniffi::setup_scaffolding!();

#[cfg(test)]
mod tests;
