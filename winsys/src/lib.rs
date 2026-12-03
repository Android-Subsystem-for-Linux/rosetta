//! Android host optional libc compatibility object for API 26.
#[cfg(all(target_os = "android", feature = "bionic26"))]
mod bionic26;
