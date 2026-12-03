use std::{env, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let proto_root = resolve_path(
        env::var_os("ROSETTA_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| manifest.join("../../contracts/proto")),
    );
    let display_proto = resolve_path(
        env::var_os("ROSETTA_DISPLAY_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| proto_root.join("rosetta/display/display.proto")),
    );
    println!("cargo:rerun-if-changed={}", display_proto.display());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed=ROSETTA_PROTO_ROOT");
    println!("cargo:rerun-if-env-changed=ROSETTA_DISPLAY_PROTO");

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(protoc);
    }
    cfg.compile_protos(&[display_proto], &[proto_root])
        .expect("generate rosetta.display protobuf messages");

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
    }
}
