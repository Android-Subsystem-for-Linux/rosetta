//! 设备上对比调用和返回的公开 API 地址偏移路径。

fn main() {
    let translated = std::env::args().any(|arg| arg == "--translated");
    let gum_mapped = std::env::args().any(|arg| arg == "--gum-mapped");
    a64shim_probes::run_call_return_probe(translated, gum_mapped);
}
