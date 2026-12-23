fn main() {
    let grpc_proto = rust_build_support::env_path("TRITON_GRPC_PROTO");
    let config_proto = rust_build_support::env_path("TRITON_CONFIG_PROTO");
    let proto_root = grpc_proto
        .parent()
        .expect("TRITON_GRPC_PROTO has parent directory")
        .to_path_buf();
    rust_build_support::compile_tonic_protos(
        &[grpc_proto, config_proto],
        &[proto_root],
        Some("kserve_v2_descriptor.bin"),
    );
}
