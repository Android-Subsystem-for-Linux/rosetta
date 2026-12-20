fn main() {
    rust_build_support::compile_proto(
        "ASL_STREAM_PROTO",
        "ASL_PROTO_ROOT",
        "contracts/proto",
        "asl/hosted/stream.proto",
        3,
    );
}
