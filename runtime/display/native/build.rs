use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ROSETTA_GFXSTREAM_LIB_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_DISPLAY").is_some()
    {
        if let Some(lib_dir) = env::var_os("ROSETTA_GFXSTREAM_LIB_DIR") {
            println!(
                "cargo:rustc-link-search=native={}",
                PathBuf::from(lib_dir).display()
            );
            println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        }
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=EGL");
        println!("cargo:rustc-link-lib=dylib=GLESv2");
        println!("cargo:rustc-link-lib=dylib=mediandk");
    }
}
