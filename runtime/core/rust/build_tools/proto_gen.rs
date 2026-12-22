//! Generates `asl.hosted.rs` from `contracts/proto/asl/hosted/executor.proto` via `prost-build`.

use std::{env, fs, path::PathBuf};

fn main() {
    let mut args = env::args_os().skip(1);
    let protoc = PathBuf::from(
        args.next()
            .expect("usage: proto_gen <protoc> <proto_root> <executor_proto> <out_rs>"),
    );
    let proto_root = PathBuf::from(args.next().expect("proto_root"));
    let executor_proto = PathBuf::from(args.next().expect("executor_proto"));
    let out_rs = PathBuf::from(args.next().expect("out_rs"));
    let tmp_out = out_rs
        .parent()
        .expect("out_rs parent")
        .join("prost_tmp_out");
    let _ = fs::remove_dir_all(&tmp_out);
    fs::create_dir_all(&tmp_out).expect("create prost temp dir");

    let mut cfg = prost_build::Config::new();
    cfg.protoc_executable(protoc);
    cfg.out_dir(&tmp_out);
    cfg.compile_protos(&[executor_proto], &[proto_root])
        .expect("generate shared executor messages");

    let generated = tmp_out.join("asl.hosted.rs");
    fs::copy(&generated, &out_rs).expect("copy generated asl.hosted.rs");
    let _ = fs::remove_dir_all(&tmp_out);
}
