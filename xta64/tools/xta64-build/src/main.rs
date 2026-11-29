//! xta64 的构建驱动。两种角色：
//! - `loader|floating-test OUTPUT [--strip]`：构建指定的 guest 程序并写入 OUTPUT；
//!   `--strip` 只用于 loader，链接时去掉符号表与调试信息，保留动态符号；
//! - 被 rustc 当作目标链接器调用（`XTA64_LINK_DRIVER`）：转交 Zig 的 clang 驱动，
//!   过滤它不接受的参数，并在链接后写入 guest 的动态链接器与 RPATH。

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const TARGET: &str = "aarch64-unknown-linux-gnu";
const LIBRARY_DIR: &str = "/mnt/asl/sysroot/lib";
/// guest 程序非 PIE，与 Box64 的 `--image-base` 链接设置一致。它只能作用于 `--target` 的产物：
/// 在 aarch64 Linux 宿主上，proc macro 与构建脚本是同一三元组的宿主产物，静态重定位会让它们失效。
const STATIC_RELOCATION: &str = "-C relocation-model=static";

/// The Cargo environment variable that configures `name` for [`TARGET`] only.
fn target_variable(name: &str) -> String {
    format!(
        "CARGO_TARGET_{}_{name}",
        TARGET.to_uppercase().replace('-', "_")
    )
}

fn main() -> Result<()> {
    if env::var_os("XTA64_LINK_DRIVER").is_some() {
        return link();
    }
    let mut arguments = env::args().skip(1);
    let usage = "usage: xta64-build loader OUTPUT [--strip] | floating-test OUTPUT";
    let target = arguments.next().context(usage)?;
    let output = PathBuf::from(arguments.next().context(usage)?);
    let options: Vec<String> = arguments.collect();
    match (target.as_str(), options.as_slice()) {
        ("loader", []) => build_loader(&output, false),
        ("loader", [strip]) if strip == "--strip" => build_loader(&output, true),
        ("floating-test", []) => build_test("xta64_floating_test", &output),
        _ => bail!(usage),
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("仓库根目录")
}

/// loader 是 Rust 静态库 + Box64 `mainobj` 的普通 C 链接；Box64 的 C `main`
/// 保持为进程入口，Box64 CMakeLists 选择的链接设置与段布局由此沿用。
fn build_loader(output: &Path, strip: bool) -> Result<()> {
    let root = workspace_root();
    let glibc = glibc_target(&root)?;
    let (rustlib, out_dir) = build_library(&root)?;
    let state = fs::read_to_string(out_dir.join("link.state"))
        .with_context(|| format!("读取 {} 中的 Box64 链接设置", out_dir.display()))?;
    let mut lines = state.lines();
    let archive = lines.next().context("链接设置缺少 mainobj")?;
    let before =
        shlex::split(lines.next().context("链接设置缺少前置参数")?).context("拆分前置参数")?;
    let after =
        shlex::split(lines.next().context("链接设置缺少后置参数")?).context("拆分后置参数")?;
    fs::create_dir_all(output).with_context(|| format!("创建 {}", output.display()))?;
    let loader = output.join("boot");
    let zig = env::var_os("XTA64_ZIG").unwrap_or_else(|| "zig".into());
    let status = Command::new(zig)
        .args(["cc", "-target", &glibc])
        .args(&before)
        .arg("-Wl,--whole-archive")
        .arg(archive)
        .arg("-Wl,--no-whole-archive")
        .arg(&rustlib)
        .arg("-lgcc_s")
        .args(&after)
        // lld 的 --strip-all 只去掉 .symtab 与调试信息，Box64 解析 wrapped 符号用的 .dynsym 保留。
        .args(strip.then_some("-Wl,--strip-all"))
        .arg("-o")
        .arg(&loader)
        .status()
        .context("运行 zig cc；构建 xta64 需要 Zig")?;
    ensure!(status.success(), "zig cc 链接 loader 失败: {status}");
    patch_interpreter(&loader)
}

/// Builds the loader's Rust static library and returns it with the OUT_DIR of the build script
/// run it was built against, both taken from Cargo's build messages.
fn build_library(root: &Path) -> Result<(PathBuf, PathBuf)> {
    let built = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .env(target_variable("RUSTFLAGS"), STATIC_RELOCATION)
        .arg("build")
        .arg("--locked")
        .arg("--profile")
        .arg("xta64")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args([
            "--package",
            "xta64",
            "--target",
            TARGET,
            "--lib",
            "--features",
            "loader",
        ])
        .arg("--message-format=json-render-diagnostics")
        .stderr(Stdio::inherit())
        .output()
        .context("运行 cargo build --lib")?;
    ensure!(
        built.status.success(),
        "cargo build --lib 失败: {}",
        built.status
    );
    let mut out_dirs = HashMap::new();
    let mut library = None;
    for line in built.stdout.split(|&byte| byte == b'\n') {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let package = message["package_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        match message["reason"].as_str() {
            Some("build-script-executed") => {
                if let Some(out_dir) = message["out_dir"].as_str() {
                    out_dirs.insert(package, PathBuf::from(out_dir));
                }
            }
            Some("compiler-artifact") if message["target"]["name"] == "xta64" => {
                let archive = message["filenames"].as_array().and_then(|files| {
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|f| f.ends_with(".a"))
                });
                if let Some(archive) = archive {
                    library = Some((package, PathBuf::from(archive)));
                }
            }
            _ => {}
        }
    }
    let (package, library) = library.context("cargo 没有报告 xta64 的静态库")?;
    let out_dir = out_dirs
        .remove(&package)
        .with_context(|| format!("cargo 没有报告 {package} 的构建脚本输出目录"))?;
    Ok((library, out_dir))
}

fn build_test(bin: &str, output: &Path) -> Result<()> {
    let root = workspace_root();
    let glibc = glibc_target(&root)?;
    let driver = env::current_exe()?;
    let status = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .arg("build")
        .arg("--locked")
        .arg("--profile")
        .arg("xta64")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["--package", "xta64", "--target", TARGET, "--bin", bin])
        .env(target_variable("LINKER"), &driver)
        .env(target_variable("RUSTFLAGS"), STATIC_RELOCATION)
        .env("XTA64_LINK_DRIVER", "1")
        .env("XTA64_GLIBC_TARGET", &glibc)
        .status()
        .context("运行 cargo build")?;
    ensure!(status.success(), "cargo build 失败: {status}");
    let artifact = root.join("target").join(TARGET).join("xta64").join(bin);
    fs::create_dir_all(output).with_context(|| format!("创建 {}", output.display()))?;
    fs::copy(&artifact, output.join(bin))
        .with_context(|| format!("复制 {}", artifact.display()))?;
    Ok(())
}

fn patch_interpreter(loader: &Path) -> Result<()> {
    let library = env::var("XTA64_LIBRARY_DIR").unwrap_or_else(|_| LIBRARY_DIR.to_owned());
    let interpreter = format!("{library}/ld-linux-aarch64.so.1");
    let patchelf = env::var_os("XTA64_PATCHELF").unwrap_or_else(|| "patchelf".into());
    let status = Command::new(patchelf)
        .args([
            "--set-interpreter",
            &interpreter,
            "--force-rpath",
            "--set-rpath",
            &library,
        ])
        .arg(loader)
        .status()
        .context("运行 patchelf；构建 xta64 需要 patchelf")?;
    ensure!(status.success(), "patchelf 失败: {status}");
    Ok(())
}

fn link() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let mut filtered = Vec::with_capacity(arguments.len());
    let mut words = arguments.into_iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            // Rust 为 globals.o 加的保护选项，Zig 的驱动器不接受。
            "-Wl,--fix-cortex-a53-843419" => {}
            // lld 已不接受并忽略该优化级别，继续传递只会产生诊断。
            "-Wl,-O1" => {}
            "-Xlinker" => match words.next() {
                Some(value) => filtered.push(format!("-Wl,{value}")),
                None => bail!("-Xlinker 缺少参数"),
            },
            _ => filtered.push(word),
        }
    }
    let zig = env::var_os("XTA64_ZIG").unwrap_or_else(|| "zig".into());
    let target = env::var("XTA64_GLIBC_TARGET")
        .context("XTA64_GLIBC_TARGET 未设置；请通过 xta64-build 构建")?;
    let status = Command::new(zig)
        .args(["cc", "-target", &target])
        .args(&filtered)
        .status()
        .context("运行 zig cc；构建 xta64 需要 Zig")?;
    ensure!(status.success(), "zig cc 链接失败: {status}");
    Ok(())
}

/// Zig 的 glibc 目标只由 CMake 工具链文件维护；构建驱动读取后传给链接驱动。
fn glibc_target(root: &Path) -> Result<String> {
    let toolchain = root.join("xta64/cmake/aarch64-linux-gnu.cmake");
    let text =
        fs::read_to_string(&toolchain).with_context(|| format!("读取 {}", toolchain.display()))?;
    let line = text
        .lines()
        .find(|line| line.contains("zig cc -target "))
        .context("工具链文件缺少 zig cc -target")?;
    let target = line
        .split("zig cc -target ")
        .nth(1)
        .context("工具链文件缺少 zig cc -target")?
        .split(|c: char| c == ')' || c.is_whitespace())
        .next()
        .context("工具链文件缺少目标三元组")?;
    Ok(target.to_owned())
}
