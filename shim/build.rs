//! 消息生成与编译产物身份；不编译或链接任何参照 DBT。

use std::{collections::BTreeSet, env, fs, path::Path, path::PathBuf};

#[path = "build_support/abi.rs"]
mod abi;

mod abi_sources {
    include!("abi/hosted_arm64_sources.rs");
}

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let schemas = root.join("../proto/src/main/proto");
    let executor = schemas.join("rosetta/hosted/executor.proto");
    println!("cargo:rerun-if-changed={}", executor.display());
    let protocol = fs::read(&executor).expect("executor protocol source");
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("protobuf compiler"))
        .compile_protos(&[executor], &[schemas])
        .expect("generate shared executor messages");

    // 文件内容和相对路径均属于身份；目录登记保证新增/删除职责文件不会漏算。
    // 测试不决定机器码或执行 ABI，不能因测试拆分使真实编译产物失效。
    let mut paths = vec![
        root.join("Cargo.toml"),
        root.join("Cargo.lock"),
        root.join("build.rs"),
    ];
    collect_sources(&root.join("build_support"), &mut paths);
    collect_sources(&root.join("abi"), &mut paths);
    let abi_sources = abi::verify(
        &root,
        abi_sources::REPO_FILES,
        abi_sources::REPO_DIRECTORIES,
        abi_sources::DIRECTORY_SUFFIXES,
    );
    collect_sources(&root.join("src"), &mut paths);
    paths.sort();
    let mut compiler = xxhash_rust::xxh3::Xxh3::new();
    hash_field(&mut compiler, b"proto/rosetta/hosted/executor.proto");
    hash_field(&mut compiler, &protocol);
    for path in abi_sources {
        let relative = path
            .strip_prefix(root.parent().expect("repository root"))
            .expect("ABI source in repository");
        hash_field(&mut compiler, relative.as_os_str().as_encoded_bytes());
        hash_field(&mut compiler, &fs::read(path).expect("Go ABI source"));
    }
    for (name, path) in configuration_inputs(&root) {
        if path.exists() {
            // 不存在的路径会让 Cargo 每次都判 stale；实际配置变化同时
            // 由 Cargo 自身跟踪，已有配置的内容也明确纳入此身份。
            println!("cargo:rerun-if-changed={}", path.display());
            hash_field(&mut compiler, name.as_bytes());
            hash_field(&mut compiler, &fs::read(path).expect("Cargo configuration"));
        }
    }
    for path in paths {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path.strip_prefix(&root).expect("source within crate");
        hash_field(&mut compiler, relative.as_os_str().as_encoded_bytes());
        hash_field(&mut compiler, &fs::read(path).expect("compiler source"));
    }
    for name in [
        "TARGET",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_CFG_TARGET_FEATURE",
        "CARGO_CFG_TARGET_ENDIAN",
        "CARGO_CFG_TARGET_POINTER_WIDTH",
        "CARGO_CFG_PANIC",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_HOME",
        "HOME",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        hash_field(&mut compiler, name.as_bytes());
        if !matches!(name, "CARGO_HOME" | "HOME") {
            hash_field(&mut compiler, env::var(name).unwrap_or_default().as_bytes());
        }
    }
    // DEBUG 是 debuginfo，不是 debug_assertions。CFG 的存在与 profile
    // 独立环境覆盖也必须参与；不能把同优化级别误当同一编译条件。
    let mut conditions: Vec<_> = env::vars()
        .filter(|(name, _)| {
            ["CARGO_FEATURE_", "CARGO_CFG_", "CARGO_PROFILE_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    conditions.sort();
    for (name, value) in conditions {
        if name.starts_with("CARGO_PROFILE_") {
            println!("cargo:rerun-if-env-changed={name}");
        }
        hash_field(&mut compiler, name.as_bytes());
        hash_field(&mut compiler, value.as_bytes());
    }
    for profile in ["DEV", "RELEASE", "TEST", "BENCH"] {
        for setting in [
            "OPT_LEVEL",
            "DEBUG",
            "SPLIT_DEBUGINFO",
            "STRIP",
            "DEBUG_ASSERTIONS",
            "OVERFLOW_CHECKS",
            "LTO",
            "PANIC",
            "INCREMENTAL",
            "CODEGEN_UNITS",
            "RPATH",
        ] {
            println!("cargo:rerun-if-env-changed=CARGO_PROFILE_{profile}_{setting}");
        }
    }
    let rustc = std::process::Command::new(env::var_os("RUSTC").expect("Rust compiler"))
        .args(["--version", "--verbose"])
        .output()
        .expect("query Rust compiler identity");
    assert!(
        rustc.status.success(),
        "Rust compiler identity query failed"
    );
    hash_field(&mut compiler, &rustc.stdout);
    println!(
        "cargo:rustc-env=SHIM_COMPILER_FINGERPRINT={:032x}",
        compiler.digest128()
    );
}

fn configuration_inputs(root: &Path) -> Vec<(String, PathBuf)> {
    let mut inputs = Vec::new();
    let mut seen = BTreeSet::new();
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(home) = cargo_home {
        for name in ["config", "config.toml"] {
            let path = home.join(name);
            seen.insert(path.clone());
            inputs.push((format!("cargo-home/{name}"), path));
        }
    }
    for (depth, directory) in root.ancestors().enumerate() {
        for name in ["config", "config.toml"] {
            let path = directory.join(".cargo").join(name);
            if seen.insert(path.clone()) {
                inputs.push((format!("cargo-ancestor-{depth}/{name}"), path));
            }
        }
    }
    inputs
}

fn collect_sources(directory: &Path, paths: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in fs::read_dir(directory).expect("compiler directory") {
        let path = entry.expect("source entry").path();
        let name = path.file_name().expect("source name");
        if name == "tests" || name == "tests.rs" {
            continue;
        }
        if path.is_dir() {
            collect_sources(&path, paths);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "rs" || extension == "S")
        {
            paths.push(path);
        }
    }
}

fn hash_field(compiler: &mut xxhash_rust::xxh3::Xxh3, value: &[u8]) {
    compiler.update(&(value.len() as u64).to_le_bytes());
    compiler.update(value);
}
