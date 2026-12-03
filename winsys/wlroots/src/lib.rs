//! Zero-guest-GLES wlroots 0.17 `LD_PRELOAD` backend bridging unmodified `labwc` to Android
//! `DisplayRole`.
#![deny(unsafe_op_in_unsafe_fn)]

pub(crate) mod proto {
    include!(concat!(env!("OUT_DIR"), "/rosetta.display.rs"));
}

#[cfg(target_os = "linux")]
mod allocator;
#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod gfxstream_proto;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod interpose;
#[cfg(target_os = "linux")]
mod output;
#[cfg(target_os = "linux")]
mod render_pass;
#[cfg(target_os = "linux")]
mod renderer;
#[cfg(target_os = "linux")]
mod seat_bridge;
#[cfg(target_os = "linux")]
mod sys;
