//! 设备上对比间接跳转原样路径与公开 API 地址偏移路径。

fn main() {
    let translated = std::env::args().any(|arg| arg == "--translated");
    a64shim::run_branch_offset_probe(translated);
}
