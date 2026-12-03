use std::{env, io, path::PathBuf};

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

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let upstream = env_dir("WINSYS_GFXSTREAM_SOURCE", "WINSYS_GFXSTREAM_MARKER")?;
    let mesa = env_dir("WINSYS_MESA_SOURCE", "WINSYS_MESA_MARKER")?;
    let sysroot = env_dir("WINSYS_GUEST_SYSROOT", "WINSYS_SYSROOT_MARKER")?;
    let includes = [
        manifest.join("include"),
        upstream.join("third_party/android/include"),
        upstream.join("third_party/opengl/include"),
        mesa.join("include"),
        mesa.join("src"),
        mesa.join("src/gfxstream/guest/platform/include"),
        mesa.join("src/gfxstream/guest/android"),
        mesa.join("src/gfxstream/guest/android/include"),
    ];
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => {
            return Err(io::Error::other(format!(
                "unsupported winsys-window target arch: {other:?}"
            )));
        }
    };
    let clang_args = [
        "-xc++".to_owned(),
        "-std=c++17".to_owned(),
        "-DANDROID".to_owned(),
        format!("--target={target}"),
        format!("--sysroot={}", sysroot.display()),
        "-nostdinc++".to_owned(),
        format!(
            "-isystem{}",
            sysroot.join("usr/lib/llvm-18/include/c++/v1").display()
        ),
        format!(
            "-isystem{}",
            sysroot.join("usr/include").join(multiarch).display()
        ),
        format!("-isystem{}", sysroot.join("usr/include").display()),
    ];
    let header = manifest.join("include/window.hpp");
    let bridge = manifest.join("src/bridge.rs");
    bindgen::Builder::default()
        .header(header.to_str().expect("UTF-8 header path"))
        .clang_args(&clang_args)
        .clang_args(includes.iter().map(|d| format!("-I{}", d.display())))
        .allowlist_type("VirtGpuCapset")
        .newtype_enum("VirtGpuCapset")
        .allowlist_var("PIPE_TEXTURE_2D|VIRGL_BIND_(RENDER_TARGET|LINEAR|SHARED)|WINSYS_.*")
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("formats.rs"))?;

    let mut cxx = cxx_build::bridge(&bridge);
    cxx.includes(includes)
        .std("c++17")
        .cpp_link_stdlib("c++")
        .define("ANDROID", None);
    cxx.compile("winsys-gfxstream-cxx");
    // cxx-build populates OUT_DIR/cxxbridge with symlinks into the build-script sandbox,
    // which become dangling once Bazel exits the action. The compiled static archive is
    // already emitted in OUT_DIR; remove cxxbridge/ before returning.
    let _ = std::fs::remove_dir_all(out.join("cxxbridge"));

    println!("cargo:rerun-if-env-changed=WINSYS_GFXSTREAM_LIBDIR");
    if let Some(libdir) = env::var_os("WINSYS_GFXSTREAM_LIBDIR") {
        println!(
            "cargo:rustc-link-search=native={}",
            PathBuf::from(libdir).display()
        );
        println!("cargo:rustc-link-lib=dylib=OpenglSystemCommon");
    }
    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/..");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libwinsys-window.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", bridge.display());
    Ok(())
}
