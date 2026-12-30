use std::{env, io, path::Path};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return Ok(());
    }
    let oboe_header = rust_build_support::env_path("OBOE_HEADER");
    let oboe_inc = oboe_header.parent().and_then(Path::parent).ok_or_else(|| {
        io::Error::other(format!("invalid OBOE_HEADER: {}", oboe_header.display()))
    })?;

    let manifest_dir = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let src_dir = manifest_dir.join("src");
    let lib_rs = src_dir.join("lib.rs");
    let bridge_hpp = src_dir.join("bridge.hpp");
    let bridge_cc = src_dir.join("bridge.cc");
    println!("cargo::rerun-if-changed={}", lib_rs.display());
    println!("cargo::rerun-if-changed={}", bridge_hpp.display());
    println!("cargo::rerun-if-changed={}", bridge_cc.display());

    let out_dir = rust_build_support::out_dir();
    let mut cxx = cxx_build::bridge(&lib_rs);
    rust_build_support::stage_cxxbridge_header(&out_dir, "lib.rs.h", "oboe_cxxbridge.h")?;
    cxx.file(&bridge_cc)
        .include(&out_dir)
        .include(&src_dir)
        .include(oboe_inc)
        .std("c++17")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .flag_if_supported("-Werror");
    cxx.compile("asl-oboe-bridge");
    rust_build_support::cleanup_cxxbridge_dir(&out_dir);
    Ok(())
}
