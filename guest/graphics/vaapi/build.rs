use std::{
    env, io,
    path::{Path, PathBuf},
};

fn env_dir(name: &str, marker_env: &str) -> io::Result<PathBuf> {
    println!("cargo:rerun-if-env-changed={name}");
    println!("cargo:rerun-if-env-changed={marker_env}");
    if let Some(p) = env::var_os(name) {
        return Ok(PathBuf::from(p));
    }
    if let Some(m) = env::var_os(marker_env) {
        let p = PathBuf::from(m);
        return p
            .parent()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other(format!("invalid marker path in {marker_env}")));
    }
    Err(io::Error::other(format!(
        "{name} or {marker_env} is required"
    )))
}

fn generate_sys_bindings(out: &Path) -> io::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let sysroot = env_dir("ASL_GUEST_SYSROOT", "ASL_SYSROOT_MARKER")?;
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => {
            return Err(io::Error::other(format!(
                "unsupported asl-vaapi target arch: {other:?}"
            )));
        }
    };
    let clang_args = [
        "-D_GNU_SOURCE".to_owned(),
        format!("--target={target}"),
        format!("--sysroot={}", sysroot.display()),
        format!(
            "-isystem{}",
            sysroot.join("usr/include").join(multiarch).display()
        ),
        format!("-isystem{}", sysroot.join("usr/include").display()),
    ];
    let header = manifest.join("wrapper.h");
    bindgen::Builder::default()
        .header(header.to_str().expect("UTF-8 header path"))
        .clang_args(&clang_args)
        .allowlist_type("VA.*|v4l2_.*|dma_buf_sync")
        .allowlist_var("VA_.*|V4L2_.*|DMA_BUF_.*|ASL_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("sys.rs"))?;

    println!("cargo:rerun-if-changed={}", header.display());
    Ok(())
}

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    generate_sys_bindings(&out)?;

    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!(
        "cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..:$ORIGIN/../private"
    );
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,asl_drv_video.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
