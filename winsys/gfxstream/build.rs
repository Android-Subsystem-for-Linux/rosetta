use std::{
    env, io,
    path::{Path, PathBuf},
    process::Command,
};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let input = |name: &str| -> io::Result<PathBuf> {
        println!("cargo:rerun-if-env-changed={name}");
        env::var_os(name).map(PathBuf::from).ok_or_else(|| {
            io::Error::other(format!(
                "{name} missing; use cmake -S winsys to build against the pinned gfxstream SDK"
            ))
        })
    };
    let upstream = input("WINSYS_GFXSTREAM_SOURCE")?;
    let libdir = input("WINSYS_GFXSTREAM_LIBDIR")?;
    let bazel = input("WINSYS_BAZEL")?;
    let query = Command::new(bazel)
        .current_dir(&upstream)
        .args([
            "query",
            "--lockfile_mode=off",
            "--noshow_progress",
            "--output=location",
            "@mesa//:mesa_gfxstream_guest_android",
        ])
        .output()?;
    if !query.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&query.stderr).into_owned(),
        ));
    }
    let location = std::str::from_utf8(&query.stdout).map_err(io::Error::other)?;
    let mesa = location
        .trim()
        .split_once(":")
        .and_then(|(file, _)| Path::new(file).parent())
        .ok_or_else(|| io::Error::other(format!("invalid Bazel package location: {location}")))?;
    let includes = [
        PathBuf::from("include"),
        upstream.join("third_party/android/include"),
        upstream.join("third_party/opengl/include"),
        mesa.join("include"),
        mesa.join("src"),
        mesa.join("src/gfxstream/guest/platform/include"),
        mesa.join("src/gfxstream/guest/android"),
        mesa.join("src/gfxstream/guest/android/include"),
    ];
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    bindgen::Builder::default()
        .header("include/window.hpp")
        .clang_args(["-xc++", "-std=c++17", "-stdlib=libc++", "-DANDROID"])
        .clang_args(includes.iter().map(|d| format!("-I{}", d.display())))
        .allowlist_type("VirtGpuCapset|VirtGpuExternalHandle")
        .newtype_enum("VirtGpuCapset")
        .allowlist_var("PIPE_TEXTURE_2D|VIRGL_BIND_(RENDER_TARGET|LINEAR|SHARED)|WINSYS_.*")
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("formats.rs"))?;
    cxx_build::bridge("src/bridge.rs")
        .includes(includes)
        .std("c++17")
        .flag("-stdlib=libc++")
        .cpp_link_stdlib("c++")
        .define("ANDROID", None)
        .compile("winsys-gfxstream-cxx");
    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!("cargo:rustc-link-lib=dylib=OpenglSystemCommon");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed=include/window.hpp");
    println!("cargo:rerun-if-changed=src/bridge.rs");
    Ok(())
}
