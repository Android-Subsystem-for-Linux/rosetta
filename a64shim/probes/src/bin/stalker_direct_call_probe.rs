//! 验证 Gum 内部窗口映射的直接调用和返回。

fn main() {
    let mapped = std::env::args().any(|arg| arg == "--gum-mapped");
    let logical_start = if std::env::args().any(|arg| arg == "--logical-start-512g") {
        512u64 << 30
    } else if std::env::args().any(|arg| arg == "--logical-start-4g") {
        4u64 << 30
    } else {
        0
    };
    a64shim_probes::run_direct_call_probe(mapped, logical_start);
}
