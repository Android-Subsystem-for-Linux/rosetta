//! Native Jetpack `GameActivity` input & `GameTextInput` IME runtime for `:app`.

pub mod engine;
pub mod evdev;
pub mod gesture;
pub mod ime;
pub mod multitouch;
pub mod pointer;
pub mod types;

#[cfg(feature = "android-activity-runtime")]
pub mod android_runtime;

#[cfg(feature = "android-activity-runtime")]
pub mod bridge;

#[cfg(feature = "android-activity-runtime")]
pub use android_runtime::android_main;

#[cfg(feature = "android-activity-runtime")]
pub use bridge::DisplayActivityBridge;

#[cfg(feature = "android-activity-runtime")]
uniffi::setup_scaffolding!();

#[cfg(test)]
mod tests;
