//! xta64 的构建驱动。两种角色：
//! - `loader|floating-test OUTPUT [--strip]`：构建指定的 guest 程序并写入 OUTPUT；
//!   `--strip` 只用于 loader，链接时去掉符号表与调试信息，保留动态符号；
//! - 被 rustc 当作目标链接器调用（`XTA64_LINK_DRIVER`）：转交 Zig 的 clang 驱动，
//!   过滤它不接受的参数，并在链接后写入 guest 的动态链接器与 RPATH。

use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const TARGET: &str = "aarch64-unknown-linux-gnu";
const LIBRARY_DIR: &str = "/sys/kernel/xta64/lib";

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
    let status = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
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
        .status()
        .context("运行 cargo build --lib")?;
    ensure!(status.success(), "cargo build --lib 失败: {status}");

    let state = fs::read_to_string(root.join("target/xta64-link.state"))
        .context("读取 Box64 链接设置；xta64 构建脚本未运行")?;
    let mut lines = state.lines();
    let archive = lines.next().context("链接设置缺少 mainobj")?;
    let before =
        shlex::split(lines.next().context("链接设置缺少前置参数")?).context("拆分前置参数")?;
    let after =
        shlex::split(lines.next().context("链接设置缺少后置参数")?).context("拆分后置参数")?;
    let rustlib = root
        .join("target")
        .join(TARGET)
        .join("xta64")
        .join("libxta64.a");
    ensure!(rustlib.is_file(), "缺少 Rust 静态库 {}", rustlib.display());
    fs::create_dir_all(output).with_context(|| format!("创建 {}", output.display()))?;
    let loader = output.join("loader");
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

fn build_test(bin: &str, output: &Path) -> Result<()> {
    let root = workspace_root();
    let glibc = glibc_target(&root)?;
    let driver = env::current_exe()?;
    let target_env = TARGET.to_uppercase().replace('-', "_");
    let linker = format!("CARGO_TARGET_{target_env}_LINKER");
    let rustflags = format!("CARGO_TARGET_{target_env}_RUSTFLAGS");
    let status = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .arg("build")
        .arg("--locked")
        .arg("--profile")
        .arg("xta64")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["--package", "xta64", "--target", TARGET, "--bin", bin])
        .env(linker, &driver)
        .env(rustflags, "-C relocation-model=static")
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
