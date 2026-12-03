use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let schemas = root.join("../proto/src/main/proto");
    let display_proto = schemas.join("rosetta/display/display.proto");
    println!("cargo:rerun-if-changed={}", display_proto.display());
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("protobuf compiler"))
        .compile_protos(&[display_proto], &[schemas])
        .expect("generate rosetta.display protobuf messages");

    println!("cargo:rerun-if-env-changed=ROSETTA_GFXSTREAM_LIB_DIR");
    if env::var_os("CARGO_FEATURE_ANDROID_DISPLAY").is_some() {
        let lib_dir = env::var("ROSETTA_GFXSTREAM_LIB_DIR")
            .expect("ROSETTA_GFXSTREAM_LIB_DIR must point to libgfxstream_backend.so directory");
        println!("cargo:rustc-link-search=native={lib_dir}");
        println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=EGL");
        println!("cargo:rustc-link-lib=dylib=GLESv2");
    }
}
