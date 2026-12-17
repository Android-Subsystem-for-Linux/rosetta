use std::{env, path::Path, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn main() {
    compile_agent_proto();

    println!("cargo:rerun-if-env-changed=ASL_GFXSTREAM_LIB_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_DISPLAY").is_some()
    {
        if let Some(lib_dir) = env::var_os("ASL_GFXSTREAM_LIB_DIR") {
            println!(
                "cargo:rustc-link-search=native={}",
                PathBuf::from(lib_dir).display()
            );
            println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        }
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=mediandk");

        #[cfg(feature = "android-display")]
        generate_android_bindings();
    }
}

fn compile_agent_proto() {
    let manifest_dir = resolve_path(PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    ));
    let workspace = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.clone());
    let proto_root = resolve_path(
        env::var_os("ASL_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("contracts/proto")),
    );
    let agent_proto = resolve_path(
        env::var_os("ASL_AGENT_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| proto_root.join("asl/display/agent.proto")),
    );
    println!("cargo:rerun-if-changed={}", agent_proto.display());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed=ASL_PROTO_ROOT");
    println!("cargo:rerun-if-env-changed=ASL_AGENT_PROTO");

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    cfg.compile_protos(&[agent_proto], &[proto_root])
        .expect("compile asl/display/agent.proto");
}

#[cfg(feature = "android-display")]
fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Bazel build")))
}

#[cfg(feature = "android-display")]
fn ndk_target_and_sysroot() -> (String, String) {
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("DISPLAY_ANDROID_API").expect("missing DISPLAY_ANDROID_API");
    println!("cargo:rerun-if-env-changed=DISPLAY_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    (
        format!("--target=aarch64-linux-android{android_api}"),
        format!("--sysroot={}", sysroot.display()),
    )
}

#[cfg(feature = "android-display")]
fn android_bindgen(target_arg: &str, sysroot_arg: &str) -> bindgen::Builder {
    bindgen::Builder::default()
        .clang_arg(target_arg)
        .clang_arg(sysroot_arg)
        .layout_tests(false)
        .generate_comments(false)
}

#[cfg(feature = "android-display")]
fn generate_android_bindings() {
    let (target_arg, sysroot_arg) = ndk_target_and_sysroot();
    let out_dir = env_path("OUT_DIR");

    // 1. Internal C++ bridge header (bridge/android_window_bridge.h).
    let bridge_h = env_path("ANDROID_WINDOW_BRIDGE_H");
    println!("cargo:rerun-if-changed={}", bridge_h.display());
    android_bindgen(&target_arg, &sysroot_arg)
        .header(bridge_h.to_str().expect("UTF-8 ANDROID_WINDOW_BRIDGE_H"))
        .allowlist_function("asl_gfxstream_.*")
        .allowlist_type("AslExternalAhb.*")
        .generate()
        .expect("generate android_window_bridge bindings")
        .write_to_file(out_dir.join("android_window_bridge_sys.rs"))
        .expect("write OUT_DIR/android_window_bridge_sys.rs");

    // 2. Upstream gfxstream stream_renderer C API headers.
    let gfxstream_marker = env_path("GFXSTREAM_MARKER");
    let gfxstream_include = gfxstream_marker
        .parent()
        .expect("GFXSTREAM_MARKER parent")
        .join("host/include");
    android_bindgen(&target_arg, &sysroot_arg)
        .header_contents(
            "stream_renderer_wrapper.h",
            "#include \"gfxstream/virtio-gpu-gfxstream-renderer-unstable.h\"\n",
        )
        .clang_arg(format!("-I{}", gfxstream_include.display()))
        .raw_line("use libc::iovec;")
        .blocklist_type("iovec")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .derive_default(true)
        .allowlist_function("stream_renderer_.*")
        .allowlist_type("stream_renderer_.*|RendererFlags")
        .allowlist_var("STREAM_RENDERER_.*|STREAM_HANDLE_TYPE_.*|STREAM_BLOB_.*")
        .generate()
        .expect("generate gfxstream stream_renderer bindings")
        .write_to_file(out_dir.join("stream_renderer_sys.rs"))
        .expect("write OUT_DIR/stream_renderer_sys.rs");
}
