//! xta64 与 Sentry 使用的绑定生成，契约各自只在一处定义：
//! - `header`：shim/abi/execution.rs 的 `/dev/shim` 执行接口经 cbindgen 生成 C 头文件；
//! - `go`：同一 ABI 的尺寸、偏移与常量，供 Sentry 的设备实现使用；
//! - `wrappers`：Box64 为 ARM64 生成的 `isSimpleWrapper` 中取值为 1 的 wrapper 清单。

use anyhow::{Context, Result, bail, ensure};
mod execution;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const USAGE: &str = "usage: xta64-bindings header OUTPUT.h | go OUTPUT.go [--check] | wrappers COMPILE_COMMANDS.json OUTPUT.h";

fn main() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["header", output] => execution::header(Path::new(output)),
        ["go", output] => execution::go(Path::new(output), false),
        ["go", output, "--check"] => execution::go(Path::new(output), true),
        ["wrappers", commands, output] => wrappers(Path::new(commands), Path::new(output)),
        _ => bail!(USAGE),
    }
}

/// xta64 不构建 dynarec，Box64 的 CMake 因而不定义 ARM64，`isSimpleWrapper` 编译为恒 0。
/// shim 的 bridge 直接调用按 AAPCS64 传参，与 Box64 ARM64 dynarec 的 `call_n` 相同，
/// 所以用 wrapper.c 的真实编译命令加 `-DARM64` 预处理，取该函数中取值非 0 的 wrapper：
/// 1 是只有整数/指针参数，其余值另有 XMM 参数或在 XMM0 返回。shim 的 x64 现场把
/// XMM0–7 留在 V0–V7，AAPCS64 的浮点参数与返回值正好在原位，不需要按取值区分。
/// 其余条件宏（NOALIGN、STATICBUILD）与 xta64 构建一致，清单中的符号都已定义。
fn wrappers(commands: &Path, output: &Path) -> Result<()> {
    let preprocessed = preprocess(commands, "/src/wrapped/generated/wrapper.c", &["-DARM64"])?;
    let start = preprocessed
        .find("int isSimpleWrapper(wrapper_t fun) {")
        .context("wrapper.c 中没有 isSimpleWrapper")?;
    let body = &preprocessed[start..];
    let body = &body[..body.find("\n}").context("isSimpleWrapper 没有结束")?];
    let mut names = Vec::new();
    for line in body.lines() {
        let Some(rest) = line.trim().strip_prefix("if (fun == &") else {
            continue;
        };
        let (name, value) = rest
            .split_once(") return ")
            .and_then(|(name, value)| Some((name, value.strip_suffix(';')?.parse::<i32>().ok()?)))
            .with_context(|| format!("无法解析 isSimpleWrapper 的分支: {line}"))?;
        if value != 0 {
            names.push(name);
        }
    }
    ensure!(
        !names.is_empty(),
        "isSimpleWrapper 中没有可直接调用的 wrapper"
    );
    let mut text = String::from(
        "/* 由 shim/tools/xta64-bindings 按 xta64 构建的 wrapper.c 编译命令加 ARM64 生成，不要手改。 */\n\
         #define XTA64_SIMPLE_WRAPPERS(X) \\\n",
    );
    for name in &names {
        text.push_str(&format!("    X({name}) \\\n"));
    }
    text.push('\n');
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, text).with_context(|| format!("write {}", output.display()))
}

/// 用 xta64 构建中 suffix 源文件的真实编译命令只做预处理，得到相同目标、宏、头文件与
/// 包含顺序的翻译单元。
fn preprocess(commands: &Path, suffix: &str, defines: &[&str]) -> Result<String> {
    let entries: Vec<serde_json::Value> = serde_json::from_slice(
        &fs::read(commands).with_context(|| format!("read {}", commands.display()))?,
    )?;
    let entry = entries
        .iter()
        .find(|entry| {
            entry["file"]
                .as_str()
                .is_some_and(|file| file.ends_with(suffix))
        })
        .with_context(|| format!("{} 中没有 {suffix}", commands.display()))?;
    let source = PathBuf::from(entry["file"].as_str().context("file")?);
    let directory = entry["directory"].as_str().context("directory")?;
    let mut words = match (&entry["arguments"], entry["command"].as_str()) {
        (serde_json::Value::Array(values), _) => values
            .iter()
            .map(|value| value.as_str().map(str::to_owned).context("argument"))
            .collect::<Result<Vec<_>>>()?,
        (_, Some(command)) => shlex::split(command).context("parse compile command")?,
        _ => bail!("compile command for {} is missing", source.display()),
    };
    let mut arguments = Vec::with_capacity(words.len());
    let mut skip_output = false;
    for word in words.drain(1..) {
        if skip_output {
            skip_output = false;
        } else if word == "-o" {
            skip_output = true;
        } else if word != "-c" {
            arguments.push(word);
        }
    }
    let result = Command::new(&words[0])
        .args(&arguments)
        .args(defines)
        .args(["-E", "-P"])
        .current_dir(directory)
        .output()
        .with_context(|| format!("spawn {}", words[0]))?;
    ensure!(
        result.status.success(),
        "preprocess {}: {}\n{}",
        source.display(),
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}
