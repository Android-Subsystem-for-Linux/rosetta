//! 设备上对比间接跳转原样路径与公开 API 地址偏移路径。

fn main() {
    let translated = std::env::args().any(|arg| arg == "--translated");
    let gum_mapped = std::env::args().any(|arg| arg == "--gum-mapped");
    let target_reg = if std::env::args().any(|arg| arg == "--x16") {
        16
    } else if std::env::args().any(|arg| arg == "--x17") {
        17
    } else {
        3
    };
    let logical_start = if std::env::args().any(|arg| arg == "--logical-start-512g") {
        512u64 << 30
    } else if std::env::args().any(|arg| arg == "--logical-start-4g") {
        4u64 << 30
    } else {
        0
    };
    a64shim_probes::run_branch_offset_probe(translated, gum_mapped, target_reg, logical_start);
}
