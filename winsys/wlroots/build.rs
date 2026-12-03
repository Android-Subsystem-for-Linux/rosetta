use std::{env, io, path::PathBuf};

fn main() -> io::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let proto_root = manifest.join("../../proto/src/main/proto");
    let display_proto = proto_root.join("rosetta/display/display.proto");
    println!("cargo:rerun-if-changed={}", display_proto.display());
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=exports.map");
    println!("cargo:rerun-if-env-changed=WINSYS_GUEST_SYSROOT");

    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("vendored protoc"))
        .compile_protos(&[display_proto], &[proto_root])?;

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }

    let sysroot = PathBuf::from(
        env::var("WINSYS_GUEST_SYSROOT")
            .expect("WINSYS_GUEST_SYSROOT must point to the Debian ARM64 sysroot"),
    );
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => panic!("unsupported wlroots-rosetta target arch: {other:?}"),
    };

    let usr_include = sysroot.join("usr/include");
    let clang_args = [
        format!("--target={target}"),
        format!("--sysroot={}", sysroot.display()),
        "-DWLR_USE_UNSTABLE".to_owned(),
        "-D_GNU_SOURCE".to_owned(),
        format!("-I{}", usr_include.display()),
        format!("-I{}", usr_include.join(multiarch).display()),
        format!("-I{}", usr_include.join("pixman-1").display()),
        format!("-I{}", usr_include.join("libdrm").display()),
    ];

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    bindgen::Builder::default()
        .header("wrapper.h")
        .clang_args(&clang_args)
        .allowlist_function("wl_.*|wlr_.*|pixman_region32_.*|xkb_.*")
        .allowlist_type("wl_.*|wlr_.*|pixman_.*|xkb_.*|input_event")
        .allowlist_var(
            "WL_.*|WLR_.*|XKB_.*|EV_.*|SYN_REPORT|BTN_LEFT|BTN_TASK|REL_.*|ABS_.*|wl_buffer_interface",
        )
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("wlr_bindings.rs"))?;

    let lib_dir = sysroot.join("usr/lib").join(multiarch);
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=wlroots");
    println!("cargo:rustc-link-lib=dylib=wayland-server");
    println!("cargo:rustc-link-lib=dylib=pixman-1");
    println!("cargo:rustc-link-lib=dylib=xkbcommon");
    println!("cargo:rustc-cdylib-link-arg=-Wl,--allow-shlib-undefined");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libwlroots-rosetta.so");
    println!(
        "cargo:rustc-cdylib-link-arg=-Wl,--version-script={}",
        manifest.join("exports.map").display()
    );
    Ok(())
}
