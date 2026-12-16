use std::{env, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_ACTIVITY_RUNTIME").is_some()
    {
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=log");

        #[cfg(feature = "android-activity-runtime")]
        generate_game_activity_bindings();
    }
}

#[cfg(feature = "android-activity-runtime")]
fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(
        env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Android Bazel build")),
    )
}

#[cfg(feature = "android-activity-runtime")]
fn generate_game_activity_bindings() {
    let clang = env_path("CLANG_PATH");
    let prefab_include = env_path("PREFAB_INCLUDE_DIR");
    let android_api = env::var("ACTIVITY_ANDROID_API").expect("missing ACTIVITY_ANDROID_API");
    println!("cargo:rerun-if-env-changed=ACTIVITY_ANDROID_API");

    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    let out_dir = env_path("OUT_DIR");
    let target_arg = format!("--target=aarch64-linux-android{android_api}");
    let sysroot_arg = format!("--sysroot={}", sysroot.display());

    bindgen::Builder::default()
        .clang_arg(target_arg)
        .clang_arg(sysroot_arg)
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
        .layout_tests(false)
        .generate_comments(false)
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
        )
        .generate()
        .expect("generate Jetpack GameActivity bindings")
        .write_to_file(out_dir.join("game_activity_sys.rs"))
        .expect("write OUT_DIR/game_activity_sys.rs");
}
