//! Linux guest GLX and the Android host's optional libc compatibility object.
#[cfg(target_os = "linux")]
mod api;
#[cfg(all(target_os = "android", feature = "bionic26"))]
mod bionic26;
#[cfg(target_os = "linux")]
mod glx;
