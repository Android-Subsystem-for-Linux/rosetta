//! 消息生成与编译产物身份；不编译或链接任何参照 DBT。

use std::{env, fs, path::Path, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn main() {
    let root = resolve_path(PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"),
    ));
    let workspace = env::var_os("ASL_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .map(resolve_path)
        .unwrap_or_else(|| {
            root.ancestors()
                .find(|dir| dir.join("Cargo.lock").is_file())
                .expect("workspace root containing Cargo.lock")
                .to_path_buf()
        });
    let schemas = resolve_path(
        env::var_os("ASL_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("contracts/proto")),
    );
    let executor = resolve_path(
        env::var_os("ASL_EXECUTOR_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| schemas.join("asl/hosted/executor.proto")),
    );
    println!("cargo:rerun-if-changed={}", executor.display());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed=ASL_PROTO_ROOT");
    println!("cargo:rerun-if-env-changed=ASL_EXECUTOR_PROTO");
    println!("cargo:rerun-if-env-changed=ASL_WORKSPACE_ROOT");
    println!("cargo:rerun-if-env-changed=HOSTED_ABI_RS");

    let protocol = fs::read(&executor).expect("executor protocol source");
    let mut prost_cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        prost_cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    prost_cfg
        .compile_protos(&[executor], &[schemas])
        .expect("generate shared executor messages");

    let hosted_abi = stage_hosted_abi();
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        build_android_binder_bridge(&root);
    }

    // 文件内容和相对路径均属于身份；目录登记保证新增/删除职责文件不会漏算。
    // 测试与离线工具（src/bin）不决定机器码或执行 ABI，不能因它们变动使真实编译产物失效。
    let mut paths = vec![
        root.join("Cargo.toml"),
        workspace.join("Cargo.lock"),
        workspace.join("contracts/abi/rust/shim/Cargo.toml"),
        root.join("build.rs"),
    ];
    collect_sources(&workspace.join("contracts/abi/rust/shim/src"), &mut paths);
    collect_sources(&root.join("src"), &mut paths);
    paths.sort();
    let mut compiler = xxhash_rust::xxh3::Xxh3::new();
    hash_field(&mut compiler, b"proto/asl/hosted/executor.proto");
    hash_field(&mut compiler, &protocol);
    hash_field(&mut compiler, b"hosted_arm64.rs");
    hash_field(&mut compiler, &hosted_abi);
    for path in paths {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path.strip_prefix(&workspace).unwrap_or_else(|_| {
            panic!(
                "source {} outside workspace {}",
                path.display(),
                workspace.display()
            )
        });
        hash_field(&mut compiler, relative.as_os_str().as_encoded_bytes());
        hash_field(&mut compiler, &fs::read(&path).expect("compiler source"));
    }
    // 编译条件取构建系统传给构建脚本的值：目标、profile、rustflags、feature 与全部 cfg
    // （含 debug_assertions 与 panic）。这些值变化时构建脚本会重跑。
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

/// asl 平台共享内存布局由 Bazel 经 `//tools/hosted-abi` 预生成，通过 `HOSTED_ABI_RS` 注入。
fn stage_hosted_abi() -> Vec<u8> {
    let source = resolve_path(PathBuf::from(
        env::var_os("HOSTED_ABI_RS")
            .expect("HOSTED_ABI_RS must point to generated hosted_arm64.rs"),
    ));
    println!("cargo:rerun-if-changed={}", source.display());
    let content = fs::read(&source)
        .unwrap_or_else(|err| panic!("read HOSTED_ABI_RS {}: {err}", source.display()));
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("build output")).join("hosted_arm64.rs");
    fs::write(&output, &content).expect("write OUT_DIR/hosted_arm64.rs");
    content
}

fn collect_sources(directory: &Path, paths: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in fs::read_dir(directory).expect("compiler directory") {
        let path = entry.expect("source entry").path();
        let name = path.file_name().expect("source name");
        if name == "tests" || name == "tests.rs" || name == "bin" {
            continue;
        }
        if path.is_dir() {
            collect_sources(&path, paths);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "rs" || extension == "S" || extension == "zstd")
        {
            paths.push(path);
        }
    }
}

fn build_android_binder_bridge(root: &Path) {
    println!("cargo:rerun-if-env-changed=EXECUTOR_AIDL_INCLUDE_DIR");
    let aidl_inc = resolve_path(PathBuf::from(
        env::var_os("EXECUTOR_AIDL_INCLUDE_DIR")
            .expect("EXECUTOR_AIDL_INCLUDE_DIR must point to generated AIDL include directory"),
    ));
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let binder_rs = manifest_dir.join("src/runtime/hosted/binder.rs");
    let binder_hpp = root.join("src/runtime/hosted/executor_binder.hpp");
    let binder_cc = root.join("src/runtime/hosted/executor_binder.cc");
    println!("cargo:rerun-if-changed={}", binder_hpp.display());
    println!("cargo:rerun-if-changed={}", binder_cc.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut cxx = cxx_build::bridge(&binder_rs);
    let generated_hdr = find_named_file(&out_dir.join("cxxbridge"), "binder.rs.h")
        .expect("cxx_build did not emit binder.rs.h");
    fs::copy(&generated_hdr, out_dir.join("binder_cxxbridge.h")).expect("stage binder_cxxbridge.h");
    cxx.file(&binder_cc)
        .include(&out_dir)
        .include(root.join("src/runtime/hosted"))
        .include(&aidl_inc)
        .std("c++20");
    cxx.compile("shim-executor-binder");
    // cxx-build 在 OUT_DIR/cxxbridge 下创建的符号链接指向构建沙盒临时输入，
    // 静态库归档完成后移除，避免 Bazel 退出 action 后留下悬空链接。
    let _ = fs::remove_dir_all(out_dir.join("cxxbridge"));
}

fn find_named_file(dir: &Path, target_name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_named_file(&path, target_name)
        {
            return Some(found);
        }
    }
    None
}

fn hash_field(compiler: &mut xxhash_rust::xxh3::Xxh3, value: &[u8]) {
    compiler.update(&(value.len() as u64).to_le_bytes());
    compiler.update(value);
}
