use std::{env, io, path::PathBuf};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return Ok(());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let cc = PathBuf::from(
        env::var_os("CC_aarch64_linux_android")
            .ok_or_else(|| io::Error::other("missing Android NDK CC_aarch64_linux_android"))?,
    );
    let ndk = cc
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| io::Error::other("invalid NDK compiler path"))?;
    bindgen::Builder::default()
        .header_contents("bionic.h", "#include <pthread.h>\n#include <execinfo.h>")
        // Declare all optional functions; their presence is tested against the running Bionic.
        .clang_arg("--target=aarch64-linux-android33")
        .clang_arg(format!("--sysroot={}", ndk.join("sysroot").display()))
        .blocklist_type("pthread_mutexattr_t")
        .raw_line("use libc::pthread_mutexattr_t;")
        .allowlist_function("pthread_mutexattr_(set|get)protocol|backtrace(_symbols)?")
        .allowlist_var("PTHREAD_PRIO_(NONE|INHERIT)")
        .dynamic_library_name("Bionic")
        .wrap_unsafe_ops(true)
        .generate_comments(false)
        .layout_tests(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("native.rs"))?;

    if let Some(header) = env::var_os("PULSE_BIONIC_HEADER").map(PathBuf::from) {
        cbindgen::Builder::new()
            .with_src("bionic26.rs")
            .with_language(cbindgen::Language::C)
            .with_include_guard("ROSETTA_PA_BIONIC_H")
            .with_sys_include("pthread.h")
            .with_documentation(false)
            .generate()
            .map_err(io::Error::other)?
            .write_to_file(&header);
    }
    println!("cargo::rerun-if-changed=bionic26.rs");
    println!("cargo::rerun-if-env-changed=CC_aarch64_linux_android");
    println!("cargo::rerun-if-env-changed=PULSE_BIONIC_HEADER");
    Ok(())
}
