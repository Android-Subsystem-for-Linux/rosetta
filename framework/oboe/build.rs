use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return Ok(());
    }
    println!("cargo::rerun-if-env-changed=OBOE_HEADER");
    let oboe_header = env::var_os("OBOE_HEADER")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("missing OBOE_HEADER from the Android Bazel build"))?;
    let oboe_inc = oboe_header.parent().and_then(Path::parent).ok_or_else(|| {
        io::Error::other(format!("invalid OBOE_HEADER: {}", oboe_header.display()))
    })?;

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let src_dir = manifest_dir.join("src");
    let lib_rs = src_dir.join("lib.rs");
    let bridge_hpp = src_dir.join("bridge.hpp");
    let bridge_cc = src_dir.join("bridge.cc");
    println!("cargo::rerun-if-changed={}", lib_rs.display());
    println!("cargo::rerun-if-changed={}", bridge_hpp.display());
    println!("cargo::rerun-if-changed={}", bridge_cc.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut cxx = cxx_build::bridge(&lib_rs);
    let generated_hdr = find_named_file(&out_dir.join("cxxbridge"), "lib.rs.h")
        .ok_or_else(|| io::Error::other("cxx_build did not emit lib.rs.h"))?;
    fs::copy(&generated_hdr, out_dir.join("oboe_cxxbridge.h"))?;
    cxx.file(&bridge_cc)
        .include(&out_dir)
        .include(&src_dir)
        .include(oboe_inc)
        .std("c++17")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .flag_if_supported("-Werror");
    cxx.compile("asl-oboe-bridge");
    // cxx-build creates symlinks under OUT_DIR/cxxbridge pointing into sandbox inputs; remove
    // them once the archive is built so Bazel actions never leave dangling links.
    let _ = fs::remove_dir_all(out_dir.join("cxxbridge"));
    Ok(())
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
