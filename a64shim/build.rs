use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let gum = root.join("../third_party/frida-gum/android-arm64");
    let header = gum.join("frida-gum.h");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    println!("cargo:rerun-if-changed={}", header.display());
    let target_android = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android");
    let ndk = env::var_os("ANDROID_NDK").map(PathBuf::from);
    let prebuilt = ndk.as_ref().map(|ndk| {
        std::fs::read_dir(ndk.join("toolchains/llvm/prebuilt"))
            .expect("NDK prebuilt 目录")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.join("sysroot/usr/include/stdint.h").exists())
            .expect("NDK 主机工具链")
    });
    if target_android {
        let prebuilt = prebuilt.as_ref().expect("Android 构建须显式设置 ANDROID_NDK");
        println!("cargo:rustc-link-search=native={}", gum.display());
        println!("cargo:rustc-link-lib=static=frida-gum");
        let clang_root = prebuilt.join("lib/clang");
        let builtins = std::fs::read_dir(&clang_root)
            .expect("NDK Clang 目录")
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("lib/linux"))
            .find(|path| path.join("libclang_rt.builtins-aarch64-android.a").exists())
            .expect("NDK arm64 compiler-rt builtins");
        println!("cargo:rustc-link-search=native={}", builtins.display());
        println!("cargo:rustc-link-lib=static=clang_rt.builtins-aarch64-android");
        for lib in ["log", "dl", "m"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }

    let mut clang_args = vec!["--target=aarch64-linux-android26".to_owned()];
    if let Some(prebuilt) = prebuilt {
        clang_args.push(format!("--sysroot={}", prebuilt.join("sysroot").display()));
    }

    bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_args(clang_args)
        .allowlist_type("GumArm64CpuContext")
        .allowlist_type("GumCpuContext")
        .allowlist_type("GumStalker.*")
        .allowlist_type("GumArm64VectorReg")
        .allowlist_type("cs_insn")
        .allowlist_function("gum_init_embedded")
        .allowlist_function("gum_stalker_is_supported")
        .allowlist_function("gum_stalker_new")
        .allowlist_function("gum_stalker_follow_me")
        .allowlist_function("gum_stalker_unfollow_me")
        .allowlist_function("gum_stalker_transformer_make_from_callback")
        .allowlist_function("gum_stalker_iterator_next")
        .allowlist_function("gum_stalker_iterator_keep")
        .allowlist_function("gum_stalker_iterator_put_callout")
        .allowlist_function("_frida_g_object_unref")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("从固定版本的 Gum 头文件生成 Rust FFI")
        .write_to_file(out.join("ffi_gum.rs"))
        .expect("写入 Gum FFI 生成件");
}
