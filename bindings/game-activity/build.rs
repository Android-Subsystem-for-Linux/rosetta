use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    println!("cargo:rustc-link-lib=dylib=android");
    println!("cargo:rustc-link-lib=dylib=log");

    let prefab_include = rust_build_support::env_path("PREFAB_INCLUDE_DIR");
    let builder = rust_build_support::android_ndk_bindgen("ACTIVITY_ANDROID_API")
        .clang_arg(format!("-I{}", prefab_include.display()))
        .header_contents(
            "game_activity_wrapper.h",
            "#include <android/input.h>\n\
             #include <android/keycodes.h>\n\
             #include <android/looper.h>\n\
             #include <game-activity/GameActivity.h>\n\
             #include <game-activity/GameActivityEvents.h>\n\
             #include <game-activity/native_app_glue/android_native_app_glue.h>\n\
             #include <game-text-input/gametextinput.h>\n",
        )
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "GameActivity_.*|GameActivityPointerAxes_.*|GameActivityMotionEvent_.*\
            |GameTextInput_.*|android_app_.*\
            |ALooper_(pollOnce|pollAll|wake|addFd|removeFd)",
        )
        .allowlist_type(
            "GameActivity.*|GameCommonInsetsType|GameTextInput.*|android_app|android_poll_source\
            |android_input_buffer|android_key_event_filter|android_motion_event_filter\
            |NativeAppGlue.*|ARect|ALooper|ShowImeFlags|HideImeFlags",
        )
        .allowlist_var(
            "APP_CMD_.*|LOOPER_ID_.*|GAMECOMMON_INSETS_.*|GAMEACTIVITY_.*|GAME_ACTIVITY_.*\
            |SPAN_UNDEFINED|SHOW_.*|HIDE_.*|TYPE_.*|IME_.*\
            |AMOTION_EVENT_.*|AKEY_EVENT_.*|AINPUT_SOURCE_.*|AKEYCODE_.*\
            |ALOOPER_POLL_.*|ALOOPER_EVENT_.*",
        );
    rust_build_support::write_bindings(builder, "game_activity_sys.rs", "Jetpack GameActivity");
}
