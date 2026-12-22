//! Android-only NDK Binder C++ bridge (`cxx_build` + `executor_binder.cc`).

use std::{env, fs, path::Path, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn find_named_file(dir: &Path, target_name: &str) -> Option<PathBuf> {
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

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    println!("cargo:rerun-if-env-changed=EXECUTOR_AIDL_INCLUDE_DIR");
    let root = resolve_path(PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"),
    ));
    let aidl_inc = resolve_path(PathBuf::from(
        env::var_os("EXECUTOR_AIDL_INCLUDE_DIR")
            .expect("EXECUTOR_AIDL_INCLUDE_DIR must point to generated AIDL include directory"),
    ));
    let binder_rs = root.join("src/runtime/hosted/binder.rs");
    let binder_hpp = root.join("src/runtime/hosted/executor_binder.hpp");
    let binder_cc = root.join("src/runtime/hosted/executor_binder.cc");
    println!("cargo:rerun-if-changed={}", binder_rs.display());
    println!("cargo:rerun-if-changed={}", binder_hpp.display());
    println!("cargo:rerun-if-changed={}", binder_cc.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut cxx = cxx_build::bridge(&binder_rs);
    let generated_hdr = find_named_file(&out_dir.join("cxxbridge"), "binder.rs.h")
        .expect("cxx_build did not emit binder.rs.h");
    fs::copy(&generated_hdr, out_dir.join("binder_cxxbridge.h")).expect("stage binder_cxxbridge.h");
    cxx.file(&binder_cc)
        .include(&out_dir)
        .include(root.join("src/runtime/hosted"))
        .include(&aidl_inc)
        .std("c++20");
    cxx.compile("shim-executor-binder");
    // cxx-build creates symlinks under OUT_DIR/cxxbridge pointing to sandbox inputs;
    // remove them after archiving so Bazel actions never leave dangling links.
    let _ = fs::remove_dir_all(out_dir.join("cxxbridge"));
}
