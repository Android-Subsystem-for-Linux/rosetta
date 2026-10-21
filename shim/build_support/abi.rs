//! 已生成 Go ABI 的源码校验；源码不放入 Gradle 会清理的 build 目录。
use std::{fs, path::Path, path::PathBuf};

include!("../abi/hosted_arm64_sources.rs");

pub fn verify(root: &Path) -> Vec<PathBuf> {
    let repository = root.parent().expect("repository root");
    let mut inputs = Vec::new();
    for &(relative, expected) in REPO_FILES {
        let path = repository.join(relative);
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = fs::read(&path).expect("read ABI source; regenerate shim/abi");
        let actual = bytes
            .iter()
            .fold(14_695_981_039_346_656_037u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(1_099_511_628_211)
            });
        assert_eq!(
            actual, expected,
            "stale Go ABI: {relative}; regenerate shim/abi"
        );
        inputs.push(path);
    }
    for &(relative, expected) in REPO_DIRECTORIES {
        let path = repository.join(relative);
        println!("cargo:rerun-if-changed={}", path.display());
        let mut names: Vec<_> = fs::read_dir(&path)
            .expect("read ABI source directory")
            .map(|entry| entry.expect("ABI source entry"))
            // Go 和再生器均会选择符号链接的 .go 文件，不能漏掉它的增加。
            .filter(|entry| entry.path().is_file())
            .map(|entry| {
                entry
                    .file_name()
                    .into_string()
                    .expect("UTF-8 ABI source name")
            })
            .filter(|name| {
                DIRECTORY_SUFFIXES
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
            })
            .collect();
        names.sort();
        assert_eq!(
            names, expected,
            "stale Go ABI directory: {relative}; regenerate shim/abi"
        );
    }
    inputs
}
