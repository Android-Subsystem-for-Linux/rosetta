use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let gum = root.join("../third_party/frida-gum/android-arm64");
    println!("cargo:rerun-if-changed=stalker.c");
    println!("cargo:rerun-if-changed=include/rosetta_shim.h");
    cc::Build::new()
        .file(root.join("stalker.c"))
        .include(root.join("include"))
        .include(&gum)
        .define("ANDROID", None)
        .flag("-ffunction-sections")
        .flag("-fdata-sections")
        .compile("rosetta_stalker");
    println!("cargo:rustc-link-search=native={}", gum.display());
    println!("cargo:rustc-link-lib=static=frida-gum");
    println!("cargo:rustc-link-lib=log");
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-link-lib=m");
}
