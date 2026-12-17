//! Bindgen-generated C FFI bindings and Prefab linkage over Jetpack `GameActivity` 4.4.2
//! (`libgame-activity.a`) and `android_native_app_glue`.

#[cfg(target_os = "android")]
#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::all,
    reason = "bindgen-generated Jetpack GameActivity C bindings"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/game_activity_sys.rs"));
}
