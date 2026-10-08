//! 从 Rust 导出定义生成 Go/cgo 使用的 C ABI 头文件。

use std::{env, path::PathBuf};

fn main() {
    let out = PathBuf::from(
        env::args_os()
            .nth(1)
            .expect("用法: gen_native_headers <输出目录>"),
    );
    std::fs::create_dir_all(&out).expect("创建生成目录");

    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("ROSETTA_SHIM_GENERATED_H".to_owned()),
        documentation: false,
        ..Default::default()
    };
    let shim = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("定位 a64shim 源码");

    cbindgen::Builder::new()
        .with_crate(shim)
        .with_config(config)
        .generate()
        .expect("根据 Rust 导出生成 C ABI")
        .write_to_file(out.join("rosetta_shim.h"));
}
