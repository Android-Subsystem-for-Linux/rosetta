//! 验证 Gum 内部窗口映射的越界控制流故障。

fn main() {
    let direct = std::env::args().any(|arg| arg == "--direct");
    let fallthrough = std::env::args().any(|arg| arg == "--fallthrough");
    let logical_start = if std::env::args().any(|arg| arg == "--logical-start-512g") {
        512u64 << 30
    } else if std::env::args().any(|arg| arg == "--logical-start-4g") {
        4u64 << 30
    } else {
        0
    };
    a64shim_probes::run_invalid_code_probe(direct, fallthrough, logical_start);
}
