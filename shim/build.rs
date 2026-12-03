//! 消息生成与编译产物身份；不编译或链接任何参照 DBT。

use std::{env, fs, path::Path, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let workspace = root.parent().expect("workspace root");
    let schemas = workspace.join("contracts/proto");
    let executor = schemas.join("rosetta/hosted/executor.proto");
    println!("cargo:rerun-if-changed={}", executor.display());
    let protocol = fs::read(&executor).expect("executor protocol source");
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("protobuf compiler"))
        .compile_protos(&[executor], &[schemas])
        .expect("generate shared executor messages");
    let hosted_abi = hosted_abi(&root);

    // 文件内容和相对路径均属于身份；目录登记保证新增/删除职责文件不会漏算。
    // 测试不决定机器码或执行 ABI，不能因测试拆分使真实编译产物失效。
    let mut paths = vec![
        root.join("Cargo.toml"),
        workspace.join("Cargo.lock"),
        workspace.join("contracts/shim-abi/Cargo.toml"),
        root.join("build.rs"),
    ];
    collect_sources(&workspace.join("contracts/shim-abi/src"), &mut paths);
    collect_sources(&root.join("src"), &mut paths);
    paths.sort();
    let mut compiler = xxhash_rust::xxh3::Xxh3::new();
    hash_field(&mut compiler, b"proto/rosetta/hosted/executor.proto");
    hash_field(&mut compiler, &protocol);
    hash_field(&mut compiler, b"hosted_arm64.rs");
    hash_field(&mut compiler, &hosted_abi);
    for path in paths {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path
            .strip_prefix(workspace)
            .expect("source within workspace");
        hash_field(&mut compiler, relative.as_os_str().as_encoded_bytes());
        hash_field(&mut compiler, &fs::read(path).expect("compiler source"));
    }
    // 编译条件取 Cargo 传给构建脚本的值：目标、profile、rustflags、feature 与全部 cfg
    // （含 debug_assertions 与 panic）。这些值变化时 Cargo 自己会重跑构建脚本。
    const EXACT: [&str; 5] = [
        "TARGET",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_ENCODED_RUSTFLAGS",
    ];
    let mut conditions: Vec<_> = env::vars()
        .filter(|(name, _)| {
            EXACT.contains(&name.as_str())
                || name.starts_with("CARGO_FEATURE_")
                || name.starts_with("CARGO_CFG_")
        })
        .collect();
    conditions.sort();
    for (name, value) in conditions {
        hash_field(&mut compiler, name.as_bytes());
        hash_field(&mut compiler, value.as_bytes());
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

/// systrap 共享内存布局取自 core 里 systrap 副本的 android/arm64 类型信息。
fn hosted_abi(root: &Path) -> Vec<u8> {
    let core = root.join("../core");
    let generator = root.join("tools/hosted-abi/main.go");
    for input in [
        generator.clone(),
        core.join("go.mod"),
        core.join("go.sum"),
        core.join("pkg/sentry/platform/systrap"),
        root.join("../3rdparty/gvisor/pkg/abi/linux"),
        root.join("../3rdparty/gvisor/pkg/hostarch"),
    ] {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    println!("cargo:rerun-if-env-changed=GO");
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("build output")).join("hosted_arm64.rs");
    let go = env::var_os("GO").unwrap_or_else(|| "go".into());
    let status = std::process::Command::new(&go)
        .arg("run")
        .arg(&generator)
        .arg(&core)
        .arg(&output)
        .current_dir(&core)
        .env_remove("GOOS")
        .env_remove("GOARCH")
        .env_remove("CGO_ENABLED")
        .status()
        .unwrap_or_else(|error| {
            panic!("run {} for {}: {error}", go.display(), generator.display())
        });
    assert!(status.success(), "{} failed: {status}", generator.display());
    fs::read(&output).expect("generated hosted ABI")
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
