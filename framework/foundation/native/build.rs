use std::{env, path::Path, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn main() {
    let manifest_dir = resolve_path(PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    ));
    let workspace = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.clone());
    let proto_root = resolve_path(
        env::var_os("ASL_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("contracts/proto")),
    );
    let stream_proto = resolve_path(
        env::var_os("ASL_STREAM_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| proto_root.join("asl/hosted/stream.proto")),
    );
    println!("cargo:rerun-if-changed={}", stream_proto.display());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed=ASL_PROTO_ROOT");
    println!("cargo:rerun-if-env-changed=ASL_STREAM_PROTO");

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    cfg.compile_protos(&[stream_proto], &[proto_root])
        .expect("compile asl/hosted/stream.proto");
}
