//! Shared host-side `build.rs` helpers for environment paths, NDK / Linux sysroot `bindgen`
//! setup, and `prost-build` Protobuf compilation.

use std::env;
use std::path::{Path, PathBuf};

/// Resolves `path` against the current working directory when relative.
pub fn resolve_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        env::current_dir().expect("current_dir").join(path)
    }
}

/// Reads a required environment variable, emitting `cargo:rerun-if-env-changed`.
pub fn env_var(key: &str) -> String {
    println!("cargo:rerun-if-env-changed={key}");
    env::var(key).unwrap_or_else(|_| panic!("missing {key} from build environment"))
}

/// Reads a required path environment variable, emitting `cargo:rerun-if-env-changed`.
pub fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(
        env::var_os(key).unwrap_or_else(|| panic!("missing {key} from build environment")),
    )
}

/// Returns `OUT_DIR` as a [`PathBuf`].
pub fn out_dir() -> PathBuf {
    env_path("OUT_DIR")
}

/// Resolves the parent directory of a marker file path passed via `marker_key`.
pub fn marker_dir(marker_key: &str) -> PathBuf {
    let marker = env_path(marker_key);
    marker.parent().map_or_else(
        || panic!("invalid marker path in {marker_key}: {}", marker.display()),
        Path::to_path_buf,
    )
}

/// Resolves a directory from `dir_key`, falling back to the parent directory of `marker_key`.
pub fn env_dir(dir_key: &str, marker_key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={dir_key}");
    println!("cargo:rerun-if-env-changed={marker_key}");
    if let Some(dir) = env::var_os(dir_key) {
        return PathBuf::from(dir);
    }
    if let Some(marker) = env::var_os(marker_key) {
        let path = PathBuf::from(marker);
        return path.parent().map_or_else(
            || panic!("invalid marker path in {marker_key}: {}", path.display()),
            Path::to_path_buf,
        );
    }
    panic!("{dir_key} or {marker_key} is required");
}

/// Resolves an optional marker file's parent directory, emitting `cargo:rerun-if-env-changed`.
pub fn opt_marker_dir(marker_key: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed={marker_key}");
    env::var_os(marker_key)
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Returns the Debian multiarch tuple for the active Cargo target architecture.
pub fn linux_multiarch() -> &'static str {
    match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => panic!("unsupported Linux target arch: {other:?}"),
    }
}

/// Returns the NDK sysroot derived from `CLANG_PATH` (`.../bin/clang` -> `.../sysroot`).
pub fn android_ndk_sysroot() -> PathBuf {
    let clang = env_path("CLANG_PATH");
    clang.parent().and_then(Path::parent).map_or_else(
        || panic!("invalid CLANG_PATH: {}", clang.display()),
        |prebuilt| prebuilt.join("sysroot"),
    )
}

/// Creates a `bindgen::Builder` targeting Android aarch64 at the explicit `android_api` level.
#[cfg(feature = "bindgen")]
pub fn android_ndk_bindgen_api(android_api: &str) -> bindgen::Builder {
    let sysroot = android_ndk_sysroot();
    bindgen::Builder::default()
        .clang_arg(format!("--target=aarch64-linux-android{android_api}"))
        .clang_arg(format!("--sysroot={}", sysroot.display()))
        .layout_tests(false)
        .generate_comments(false)
}

/// Creates a `bindgen::Builder` targeting Android aarch64 using the API level stored in `api_key`.
#[cfg(feature = "bindgen")]
pub fn android_ndk_bindgen(api_key: &str) -> bindgen::Builder {
    let api = env_var(api_key);
    android_ndk_bindgen_api(&api)
}

/// Creates a `bindgen::Builder` targeting a Linux GNU sysroot with standard `-isystem` paths.
#[cfg(feature = "bindgen")]
pub fn linux_sysroot_bindgen(sysroot: &Path, target: &str, multiarch: &str) -> bindgen::Builder {
    bindgen::Builder::default()
        .clang_arg(format!("--target={target}"))
        .clang_arg(format!("--sysroot={}", sysroot.display()))
        .clang_arg(format!(
            "-isystem{}",
            sysroot.join("usr/include").join(multiarch).display()
        ))
        .clang_arg(format!("-isystem{}", sysroot.join("usr/include").display()))
        .layout_tests(false)
        .generate_comments(false)
}

/// Generates bindings and writes them to `OUT_DIR/<out_file>`.
#[cfg(feature = "bindgen")]
pub fn write_bindings(builder: bindgen::Builder, out_file: &str, label: &str) {
    let out_path = out_dir().join(out_file);
    builder
        .generate()
        .unwrap_or_else(|err| panic!("generate {label} bindings: {err}"))
        .write_to_file(&out_path)
        .unwrap_or_else(|err| panic!("write {}: {err}", out_path.display()));
}

/// Compiles one `.proto` file with `prost-build`, resolving paths from Bazel env vars or
/// falling back to workspace-relative paths for direct Cargo builds.
#[cfg(feature = "prost")]
pub fn compile_proto(
    proto_env_key: &str,
    root_env_key: &str,
    default_root_rel: &str,
    default_proto_rel: &str,
) {
    let manifest_dir = resolve_path(env_path("CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
        .unwrap_or(manifest_dir.as_path());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed={root_env_key}");
    println!("cargo:rerun-if-env-changed={proto_env_key}");

    let proto_root = resolve_path(
        env::var_os(root_env_key).map_or_else(|| workspace.join(default_root_rel), PathBuf::from),
    );
    let proto_file = resolve_path(
        env::var_os(proto_env_key)
            .map_or_else(|| proto_root.join(default_proto_rel), PathBuf::from),
    );
    println!("cargo:rerun-if-changed={}", proto_file.display());

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    cfg.compile_protos(&[proto_file], &[proto_root])
        .unwrap_or_else(|err| panic!("compile {default_proto_rel}: {err}"));
}

/// Compiles one or more `.proto` files with `tonic-prost-build` and optionally writes a
/// serialized `FileDescriptorSet` into `OUT_DIR` (for `prost-reflect` textproto parsing).
#[cfg(feature = "tonic")]
pub fn compile_tonic_protos(
    proto_files: &[PathBuf],
    proto_roots: &[PathBuf],
    descriptor_filename: Option<&str>,
) {
    println!("cargo:rerun-if-env-changed=PROTOC");
    let resolved_files: Vec<PathBuf> = proto_files
        .iter()
        .cloned()
        .map(resolve_path)
        .inspect(|p| println!("cargo:rerun-if-changed={}", p.display()))
        .collect();
    let resolved_roots: Vec<PathBuf> = proto_roots.iter().cloned().map(resolve_path).collect();

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    if let Some(desc_name) = descriptor_filename {
        cfg.file_descriptor_set_path(out_dir().join(desc_name));
    }

    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_with_config(cfg, &resolved_files, &resolved_roots)
        .unwrap_or_else(|err| panic!("compile tonic protos {resolved_files:?}: {err}"));
}
