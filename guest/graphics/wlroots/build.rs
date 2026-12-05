use std::{env, io, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn env_parent(var: &str, levels: usize) -> PathBuf {
    println!("cargo:rerun-if-env-changed={var}");
    let raw = env::var_os(var).unwrap_or_else(|| panic!("{var} must be set"));
    let mut path = resolve_path(PathBuf::from(raw));
    for _ in 0..levels {
        path = path
            .parent()
            .unwrap_or_else(|| panic!("{var} lacks {levels} parent levels"))
            .to_path_buf();
    }
    path
}

fn main() -> io::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let proto_root = resolve_path(
        env::var_os("ROSETTA_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| manifest.join("../../../contracts/proto")),
    );
    let display_proto = resolve_path(
        env::var_os("ROSETTA_DISPLAY_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| proto_root.join("rosetta/display/display.proto")),
    );
    println!("cargo:rerun-if-changed={}", display_proto.display());
    println!(
        "cargo:rerun-if-changed={}",
        manifest.join("wrapper.h").display()
    );
    println!("cargo:rerun-if-env-changed=PROTOC");

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(protoc);
    }
    cfg.compile_protos(&[display_proto], &[proto_root])?;

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }

    let sysroot = env_parent("WINSYS_SYSROOT_MARKER", 1);
    let comp_sysroot = env_parent("COMPOSITOR_SYSROOT_MARKER", 1);
    let wlr_src_inc = env_parent("WLR_SRC_HEADER", 2);
    let wlr_gen_inc = env_parent("WLR_GEN_HEADER", 2);
    let wl_src_inc = env_parent("WAYLAND_SRC_HEADER", 1);
    let wl_gen_inc = env_parent("WAYLAND_GEN_HEADER", 1);
    let drm_inc = env_parent("LIBDRM_FOURCC_HEADER", 1);

    let target = env::var("TARGET").expect("TARGET");
    let multiarch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-gnu",
        Ok("x86_64") => "x86_64-linux-gnu",
        other => panic!("unsupported asl-compositor-backend target arch: {other:?}"),
    };

    let usr_include = sysroot.join("usr/include");
    let comp_include = comp_sysroot.join("usr/include");
    let clang_args = [
        format!("--target={target}"),
        format!("--sysroot={}", sysroot.display()),
        "-DWLR_USE_UNSTABLE".to_owned(),
        "-DWLR_PRIVATE=".to_owned(),
        "-D_GNU_SOURCE".to_owned(),
        format!("-I{}", wlr_gen_inc.display()),
        format!("-I{}", wlr_src_inc.display()),
        format!("-I{}", wl_gen_inc.display()),
        format!("-I{}", wl_src_inc.display()),
        format!("-I{}", drm_inc.display()),
        format!("-I{}", comp_include.join("pixman-1").display()),
        format!("-I{}", comp_include.display()),
        format!("-isystem{}", usr_include.join(multiarch).display()),
        format!("-isystem{}", usr_include.display()),
    ];

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let wrapper = manifest.join("wrapper.h");
    bindgen::Builder::default()
        .header(wrapper.to_str().expect("UTF-8 wrapper.h path"))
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

    Ok(())
}
