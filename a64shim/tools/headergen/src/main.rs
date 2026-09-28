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
        "rosetta_exceptor_add_probe".to_owned(),
        "rosetta_stalker_new_probe".to_owned(),
        "rosetta_stalker_free_probe".to_owned(),
        "rosetta_stalker_set_exit_target".to_owned(),
        "rosetta_stalker_set_exit_stack".to_owned(),
        "rosetta_stalker_deactivate_current".to_owned(),
        "rosetta_stalker_activate_current".to_owned(),
        "rosetta_stalker_prepare_resume".to_owned(),
        "rosetta_stalker_transform_count_probe".to_owned(),
        "rosetta_stalker_prefetch_probe".to_owned(),
        "rosetta_stalker_body_probe".to_owned(),
        "rosetta_stalker_recompile_probe".to_owned(),
        "rosetta_stalker_clear_cache_probe".to_owned(),
        "rosetta_stalker_prepare_entry_probe".to_owned(),
        "rosetta_stalker_set_dispatch_probe".to_owned(),
        "rosetta_stalker_set_native_stack_probe".to_owned(),
        "rosetta_stalker_request_switch_probe".to_owned(),
        "rosetta_stalker_clear_switch_probe".to_owned(),
        "cs_open".to_owned(),
        "cs_option".to_owned(),
        "cs_disasm".to_owned(),
        "cs_free".to_owned(),
        "cs_close".to_owned(),
    ];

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
