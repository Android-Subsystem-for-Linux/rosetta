//! Generates `asl.hosted.rs` from `contracts/proto/asl/hosted/executor.proto` via
//! `rust_build_support::compile_proto`.

fn main() {
    rust_build_support::compile_proto(
        "ASL_EXECUTOR_PROTO",
        "ASL_PROTO_ROOT",
        "contracts/proto",
        "asl/hosted/executor.proto",
    );
}
