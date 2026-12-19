fn main() {
    rust_build_support::compile_proto(
        "ASL_AGENT_PROTO",
        "ASL_PROTO_ROOT",
        "contracts/proto",
        "asl/display/agent.proto",
        3,
    );
}
