//! 本仓 uniffi Kotlin 绑定的生成入口：`uniffi-bindgen-local <library> <config> <out_dir>`。
use camino::Utf8PathBuf;
use uniffi_bindgen::{
    BindgenPaths, BindgenPathsLayer,
    bindings::{GenerateOptions, TargetLanguage, generate_with_bindgen_paths},
};

struct SingleConfigLayer(Utf8PathBuf);

impl BindgenPathsLayer for SingleConfigLayer {
    fn get_config_path(&self, _crate_name: &str) -> Option<Utf8PathBuf> {
        Some(self.0.clone())
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let source = Utf8PathBuf::from(args.next().expect("缺少 library 路径"));
    let config = Utf8PathBuf::from(args.next().expect("缺少 uniffi.toml 路径"));
    let out_dir = Utf8PathBuf::from(args.next().expect("缺少 out-dir"));
    if args.next().is_some() {
        anyhow::bail!("参数过多：uniffi-bindgen-local <library> <config> <out_dir>");
    }
    let mut paths = BindgenPaths::default();
    paths.add_layer(SingleConfigLayer(config));
    generate_with_bindgen_paths(
        GenerateOptions {
            languages: vec![TargetLanguage::Kotlin],
            source,
            features: Vec::new(),
            all_features: false,
            no_default_features: false,
            target: None,
            out_dir,
            config_override: None,
            format: false,
            crate_filter: None,
            metadata_no_deps: true,
        },
        paths,
    )
}
