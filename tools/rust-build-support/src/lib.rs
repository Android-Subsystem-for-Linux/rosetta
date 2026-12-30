//! Shared host-side `build.rs` helpers for environment paths, `cxx-build` staging/cleanup,
//! NDK / Linux sysroot `bindgen` setup, and `prost-build` Protobuf compilation.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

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

/// Recursively searches `dir` for the first entry whose file name matches `target_name`.
pub fn find_named_file(dir: &Path, target_name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_named_file(&path, target_name)
        {
            return Some(found);
        }
    }
    None
}

/// Copies the `cxx-build` generated header `generated_name` from `out_dir/cxxbridge` to
/// `out_dir/<staged_name>` so C++ sources can include a stable header path.
pub fn stage_cxxbridge_header(
    out_dir: &Path,
    generated_name: &str,
    staged_name: &str,
) -> io::Result<PathBuf> {
    let generated = find_named_file(&out_dir.join("cxxbridge"), generated_name)
        .ok_or_else(|| io::Error::other(format!("cxx_build did not emit {generated_name}")))?;
    let staged = out_dir.join(staged_name);
    fs::copy(&generated, &staged)?;
    Ok(staged)
}

/// Removes `out_dir/cxxbridge` after `cxx_build::Build::compile` finishes.
///
/// `cxx-build` creates symlinks under `OUT_DIR/cxxbridge` pointing into build-script sandbox
/// inputs; removing the tree after archiving prevents Bazel actions from leaving dangling links.
pub fn cleanup_cxxbridge_dir(out_dir: &Path) {
    let _ = fs::remove_dir_all(out_dir.join("cxxbridge"));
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

/// Creates a `bindgen::Builder` for the active Cargo target: Android builds use the NDK sysroot
/// and `api_key`; host Linux/macOS builds use the default system toolchain headers.
#[cfg(feature = "bindgen")]
pub fn target_bindgen(api_key: &str) -> bindgen::Builder {
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("android") => android_ndk_bindgen(api_key),
        _ => bindgen::Builder::default()
            .layout_tests(false)
            .generate_comments(false),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, PoisonError};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn resolve_path_keeps_absolute_and_joins_relative() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let abs = env::temp_dir().join("abs_file");
        assert_eq!(resolve_path(abs.clone()), abs);
        let rel = PathBuf::from("sub/file.rs");
        assert_eq!(
            resolve_path(rel.clone()),
            env::current_dir().unwrap().join(rel)
        );
    }

    #[test]
    fn marker_dir_and_env_dir_resolve_parent_directories() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let base = env::temp_dir().join(format!("rbs_test_{}", std::process::id()));
        let marker = base.join("include/marker.h");
        let dir_key = "RBS_TEST_DIR_KEY";
        let marker_key = "RBS_TEST_MARKER_KEY";
        // SAFETY: ENV_LOCK serializes all tests in this crate that read or mutate process env.
        unsafe {
            env::remove_var(dir_key);
            env::set_var(marker_key, &marker);
        }
        assert_eq!(marker_dir(marker_key), base.join("include"));
        assert_eq!(opt_marker_dir(marker_key), Some(base.join("include")));
        assert_eq!(env_dir(dir_key, marker_key), base.join("include"));

        let explicit = base.join("explicit");
        // SAFETY: ENV_LOCK is held for the duration of this test.
        unsafe {
            env::set_var(dir_key, &explicit);
        }
        assert_eq!(env_dir(dir_key, marker_key), explicit);
        // SAFETY: ENV_LOCK is held for the duration of this test.
        unsafe {
            env::remove_var(dir_key);
            env::remove_var(marker_key);
        }
    }

    #[test]
    fn android_ndk_sysroot_derives_from_clang_path() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let clang = PathBuf::from("/opt/ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/clang");
        // SAFETY: ENV_LOCK serializes all tests in this crate that read or mutate process env.
        unsafe {
            let prev = env::var_os("CLANG_PATH");
            env::set_var("CLANG_PATH", &clang);
            let got = android_ndk_sysroot();
            match prev {
                Some(v) => env::set_var("CLANG_PATH", v),
                None => env::remove_var("CLANG_PATH"),
            }
            assert_eq!(
                got,
                PathBuf::from("/opt/ndk/toolchains/llvm/prebuilt/linux-x86_64/sysroot")
            );
        }
    }

    #[test]
    fn linux_multiarch_maps_supported_arches() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: ENV_LOCK serializes all tests in this crate that read or mutate process env.
        unsafe {
            let prev = env::var_os("CARGO_CFG_TARGET_ARCH");
            env::set_var("CARGO_CFG_TARGET_ARCH", "aarch64");
            let aarch64 = linux_multiarch();
            env::set_var("CARGO_CFG_TARGET_ARCH", "x86_64");
            let x86_64 = linux_multiarch();
            match prev {
                Some(v) => env::set_var("CARGO_CFG_TARGET_ARCH", v),
                None => env::remove_var("CARGO_CFG_TARGET_ARCH"),
            }
            assert_eq!(aarch64, "aarch64-linux-gnu");
            assert_eq!(x86_64, "x86_64-linux-gnu");
        }
    }

    #[test]
    fn cxxbridge_helpers_find_stage_and_cleanup() {
        let root = env::temp_dir().join(format!("rbs_cxxbridge_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("cxxbridge/include/pkg/src");
        fs::create_dir_all(&nested).unwrap();
        let src_hdr = nested.join("lib.rs.h");
        fs::write(&src_hdr, b"// generated header\n").unwrap();

        assert_eq!(
            find_named_file(&root.join("cxxbridge"), "lib.rs.h"),
            Some(src_hdr)
        );
        assert_eq!(find_named_file(&root.join("cxxbridge"), "missing.h"), None);

        let staged = stage_cxxbridge_header(&root, "lib.rs.h", "demo_cxxbridge.h").unwrap();
        assert_eq!(staged, root.join("demo_cxxbridge.h"));
        assert_eq!(fs::read(&staged).unwrap(), b"// generated header\n");

        cleanup_cxxbridge_dir(&root);
        assert!(!root.join("cxxbridge").exists());
        assert!(staged.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
