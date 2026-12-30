//! Android-only NDK Binder C++ bridge (`cxx_build` + `executor_binder.cc`).

use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let root = rust_build_support::resolve_path(rust_build_support::env_path("CARGO_MANIFEST_DIR"));
    let aidl_inc =
        rust_build_support::resolve_path(rust_build_support::env_path("EXECUTOR_AIDL_INCLUDE_DIR"));
    let binder_rs = root.join("src/runtime/hosted/binder.rs");
    let binder_hpp = root.join("src/runtime/hosted/executor_binder.hpp");
    let binder_cc = root.join("src/runtime/hosted/executor_binder.cc");
    println!("cargo:rerun-if-changed={}", binder_rs.display());
    println!("cargo:rerun-if-changed={}", binder_hpp.display());
    println!("cargo:rerun-if-changed={}", binder_cc.display());

    let out_dir = rust_build_support::out_dir();
    let mut cxx = cxx_build::bridge(&binder_rs);
    rust_build_support::stage_cxxbridge_header(&out_dir, "binder.rs.h", "binder_cxxbridge.h")
        .expect("stage binder_cxxbridge.h");
    cxx.file(&binder_cc)
        .include(&out_dir)
        .include(root.join("src/runtime/hosted"))
        .include(&aidl_inc)
        .std("c++20");
    cxx.compile("shim-executor-binder");
    rust_build_support::cleanup_cxxbridge_dir(&out_dir);
}
