//! 本仓 uniffi Kotlin 绑定的生成入口:形式 `uniffi-bindgen-local <library> <config> <out_dir>`。
//! uniffi 0.32 的 cli 模块不公开,这里直接驱动公开的 bindings::generate API。
use camino::Utf8PathBuf;
use uniffi_bindgen::bindings::{generate, GenerateOptions, TargetLanguage};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let source = Utf8PathBuf::from(args.next().expect("缺少 library 路径"));
    let config = Utf8PathBuf::from(args.next().expect("缺少 uniffi.toml 路径"));
    let out_dir = Utf8PathBuf::from(args.next().expect("缺少 out-dir"));
    if args.next().is_some() {
        anyhow::bail!("参数过多:uniffi-bindgen-local <library> <config> <out_dir>");
    }
    generate(GenerateOptions {
        languages: vec![TargetLanguage::Kotlin],
        source,
        out_dir,
        config_override: Some(config),
        format: false,
        crate_filter: None,
        metadata_no_deps: true,
    })
}
