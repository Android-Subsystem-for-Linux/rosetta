//! 从 Rust 导出定义生成 Go/cgo 使用的 C ABI 头文件。

use std::{env, path::PathBuf};

fn main() {
    let out = PathBuf::from(
        env::args_os()
            .nth(1)
            .expect("用法: gen_native_headers <输出目录>"),
    );
    std::fs::create_dir_all(&out).expect("创建生成目录");

    let mut config = cbindgen::Config::default();
    config.language = cbindgen::Language::C;
    config.include_guard = Some("ROSETTA_SHIM_GENERATED_H".to_owned());
    config.documentation = false;
    config.export.exclude = vec![
        "rosetta_stalker_new_probe".to_owned(),
        "rosetta_stalker_free_probe".to_owned(),
    ];

    cbindgen::Builder::new()
        .with_crate(env!("CARGO_MANIFEST_DIR"))
        .with_config(config)
        .generate()
        .expect("根据 Rust 导出生成 C ABI")
        .write_to_file(out.join("rosetta_shim.h"));
}
