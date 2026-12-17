//! Bindgen-generated C FFI bindings over the pinned embedded PulseAudio 17.0 core & native
//! protocol shared libraries (`libpulse.so`, `libpulsecommon-17.0.so`, `libpulsecore-17.0.so`,
//! `libprotocol-native.so`).

#[cfg(target_os = "android")]
#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unsafe_op_in_unsafe_fn,
    unnecessary_transmutes,
    unused_imports,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    reason = "bindgen output from the pinned PulseAudio internal C headers"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/pulse.rs"));
}
