//! xta64 的构建入口：Box64 兼容层由 Box64 自己的 CMakeLists 构建，这里负责复制
//! 只读源码、生成 Box64 绑定与 wrapper 清单、核对 C 导出签名，并把链接设置交给 cargo。

#[path = "build_script/bindings.rs"]
mod bindings;
#[path = "build_script/box64.rs"]
mod box64;

use anyhow::{Context, Result, ensure};
use std::{env, path::PathBuf};

fn main() -> Result<()> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let repo = manifest
        .parent()
        .context("xta64 位于仓库根目录下")?
        .to_path_buf();
    let out = PathBuf::from(env::var("OUT_DIR")?);
    ensure!(
        env::var("CARGO_CFG_TARGET_ARCH")? == "aarch64",
        "xta64 只构建 aarch64 Linux guest 程序"
    );
    ensure!(
        env::var("CARGO_CFG_TARGET_OS")? == "linux",
        "xta64 只构建 aarch64 Linux guest 程序"
    );

    for path in [
        manifest.join("Cargo.toml"),
        manifest.join("build.rs"),
        manifest.join("build_script"),
        manifest.join("cmake"),
        manifest.join("interop"),
        manifest.join("src"),
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        repo.join("third_party/box64").display()
    );

    let prepared = box64::prepare(&repo, &out)?;
    bindings::c_header(&manifest, &out)?;
    box64::configure(&repo, &manifest, &out, &prepared)?;
    bindings::rust_bindings(&out, &prepared)?;
    box64::build(&prepared)?;
    box64::write_link_state(&repo, &prepared)?;
    Ok(())
}
