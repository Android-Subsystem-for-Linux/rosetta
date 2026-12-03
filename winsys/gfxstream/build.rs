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
                "{name} missing; use :winsys:guestGraphics to build against the pinned gfxstream SDK"
            ))
        })
    };
    let upstream = input("WINSYS_GFXSTREAM_SOURCE")?;
    let libdir = input("WINSYS_GFXSTREAM_LIBDIR")?;
    println!("cargo:rerun-if-env-changed=WINSYS_MESA_SOURCE");
    println!("cargo:rerun-if-env-changed=WINSYS_GUEST_SYSROOT");
    let mesa = match env::var_os("WINSYS_MESA_SOURCE") {
        Some(path) => PathBuf::from(path),
        None => query_mesa(&input("WINSYS_BAZEL")?, &upstream)?,
    };
    let sysroot = env::var_os("WINSYS_GUEST_SYSROOT").map(PathBuf::from);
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
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut clang_args = vec![
        "-xc++".to_owned(),
        "-std=c++17".to_owned(),
        "-DANDROID".to_owned(),
    ];
    if let Some(root) = &sysroot {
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
        clang_args.extend([
            format!("--target={target}"),
            format!("--sysroot={}", root.display()),
            "-nostdinc++".to_owned(),
            format!(
                "-isystem{}",
                root.join("usr/lib/llvm-18/include/c++/v1").display()
            ),
            format!(
                "-isystem{}",
                root.join("usr/include").join(multiarch).display()
            ),
        ]);
    } else {
        clang_args.push("-stdlib=libc++".to_owned());
    }
    bindgen::Builder::default()
        .header("include/window.hpp")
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

    let mut cxx = cxx_build::bridge("src/bridge.rs");
    cxx.includes(includes)
        .std("c++17")
        .cpp_link_stdlib("c++")
        .define("ANDROID", None);
    if sysroot.is_none() {
        cxx.flag("-stdlib=libc++");
    }
    cxx.compile("winsys-gfxstream-cxx");

    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!("cargo:rustc-link-lib=dylib=OpenglSystemCommon");
    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/..");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libwinsys-window.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed=include/window.hpp");
    println!("cargo:rerun-if-changed=src/bridge.rs");
    Ok(())
}

fn query_mesa(bazel: &Path, upstream: &Path) -> io::Result<PathBuf> {
    let query = Command::new(bazel)
        .current_dir(upstream)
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
    location
        .trim()
        .split_once(':')
        .and_then(|(file, _)| Path::new(file).parent())
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other(format!("invalid Bazel package location: {location}")))
}
