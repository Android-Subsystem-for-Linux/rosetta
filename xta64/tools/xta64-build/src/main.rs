//! xta64 的构建驱动。两种角色：
//! - `loader|floating-test OUTPUT`：构建指定的 guest 程序并复制到 OUTPUT；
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
    let target = arguments
        .next()
        .context("usage: xta64-build loader|floating-test OUTPUT")?;
    let output = PathBuf::from(arguments.next().context("缺少输出目录")?);
    ensure!(arguments.next().is_none(), "多余参数");
    let (bin, name) = match target.as_str() {
        "loader" => ("loader", "loader"),
        "floating-test" => ("xta64_floating_test", "xta64_floating_test"),
        _ => bail!("未知目标 {target}；可选 loader 或 floating-test"),
    };
    build(bin, name, &output)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("仓库根目录")
}

fn build(bin: &str, name: &str, output: &Path) -> Result<()> {
    let root = workspace_root();
    let driver = env::current_exe()?;
    let glibc = glibc_target(&root)?;
    let target_env = TARGET.to_uppercase().replace('-', "_");
    let linker = format!("CARGO_TARGET_{target_env}_LINKER");
    let rustflags = format!("CARGO_TARGET_{target_env}_RUSTFLAGS");
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command
        .arg("build")
        .arg("--locked")
        .arg("--profile")
        .arg("xta64")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["--package", "xta64", "--target", TARGET, "--bin", bin]);
    if bin == "loader" {
        command.args(["--features", "loader"]);
    }
    let status = command
        .env(linker, &driver)
        .env(rustflags, "-C relocation-model=static")
        .env("XTA64_LINK_DRIVER", "1")
        .env("XTA64_LIBRARY_DIR", LIBRARY_DIR)
        .env("XTA64_GLIBC_TARGET", &glibc)
        .env(
            "XTA64_PATCH_INTERPRETER",
            if bin == "loader" { "1" } else { "0" },
        )
        .status()
        .context("运行 cargo build")?;
    ensure!(status.success(), "cargo build 失败: {status}");
    let artifact = root.join("target").join(TARGET).join("xta64").join(bin);
    fs::create_dir_all(output).with_context(|| format!("创建 {}", output.display()))?;
    fs::copy(&artifact, output.join(name))
        .with_context(|| format!("复制 {}", artifact.display()))?;
    Ok(())
}

fn link() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let output = output_path(&arguments)?;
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
    if env::var("XTA64_PATCH_INTERPRETER").as_deref() != Ok("1") {
        return Ok(());
    }
    let library = env::var("XTA64_LIBRARY_DIR").unwrap_or_else(|_| LIBRARY_DIR.to_owned());
    let loader = format!("{library}/ld-linux-aarch64.so.1");
    let patchelf = env::var_os("XTA64_PATCHELF").unwrap_or_else(|| "patchelf".into());
    let status = Command::new(patchelf)
        .args([
            "--set-interpreter",
            &loader,
            "--force-rpath",
            "--set-rpath",
            &library,
        ])
        .arg(&output)
        .status()
        .context("运行 patchelf；构建 xta64 需要 patchelf")?;
    ensure!(status.success(), "patchelf 失败: {status}");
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

fn output_path(arguments: &[String]) -> Result<PathBuf> {
    for (index, argument) in arguments.iter().enumerate() {
        if argument == "-o" {
            return arguments
                .get(index + 1)
                .map(PathBuf::from)
                .context("-o 缺少输出路径");
        }
        if let Some(path) = argument.strip_prefix("-o") {
            return Ok(PathBuf::from(path));
        }
        if let Some(path) = argument.strip_prefix('@')
            && let Some(output) = response_output(Path::new(path))?
        {
            return Ok(output);
        }
    }
    bail!("链接参数中没有 -o")
}

fn response_output(path: &Path) -> Result<Option<PathBuf>> {
    let text = fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
    let words = shlex::split(&text).unwrap_or_else(|| text.lines().map(str::to_owned).collect());
    Ok(output_path(&words).ok())
}
