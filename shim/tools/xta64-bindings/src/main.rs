//! xta64 与 shim 之间的双向绑定生成，契约各自只在一处定义：
//! - `header`：shim/abi/xta64.rs 的 gate 常量与类型经 cbindgen 生成 xta64 使用的 C 头文件；
//! - `layout`：Box64 的 x64emu_t 按 xta64 的实际编译命令预处理后经 bindgen 生成 Rust 布局；
//! - `wrappers`：Box64 为 ARM64 生成的 `isSimpleWrapper` 中取值为 1 的 wrapper 清单。

use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const USAGE: &str = "usage: xta64-bindings header OUTPUT.h | layout COMPILE_COMMANDS.json OUTPUT.rs [--check] | wrappers COMPILE_COMMANDS.json OUTPUT.h";

fn main() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["header", output] => header(Path::new(output)),
        ["layout", commands, output] => layout(Path::new(commands), Path::new(output), false),
        ["layout", commands, output, "--check"] => {
            layout(Path::new(commands), Path::new(output), true)
        }
        ["wrappers", commands, output] => wrappers(Path::new(commands), Path::new(output)),
        _ => bail!(USAGE),
    }
}

fn header(output: &Path) -> Result<()> {
    let abi = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../abi/xta64.rs");
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("XTA64_GATE_H".into()),
        autogen_warning: Some(
            "/* 由 shim/tools/xta64-bindings 从 shim/abi/xta64.rs 生成，不要手改。 */".into(),
        ),
        no_includes: true,
        sys_includes: vec!["stdint.h".into()],
        enumeration: cbindgen::EnumConfig {
            prefix_with_name: true,
            ..Default::default()
        },
        // gate 由 HLT 而不是导出函数连接，类型需要显式列出。
        export: cbindgen::ExportConfig {
            include: vec![
                "Xta64Exit".into(),
                "Xta64Event".into(),
                "Xta64Bridges".into(),
                "Xta64Options".into(),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    let bindings = cbindgen::Builder::new()
        .with_config(config)
        .with_src(&abi)
        .generate()
        .with_context(|| format!("cbindgen {}", abi.display()))?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    bindings.write_to_file(output);
    Ok(())
}

fn layout(commands: &Path, output: &Path, check: bool) -> Result<()> {
    let preprocessed = preprocess(commands, "/src/emu/x64emu.c", &[])?;
    let bindings = bindgen::Builder::default()
        .header_contents("x64emu_private.i", &preprocessed)
        .clang_arg("--target=aarch64-unknown-linux-gnu")
        .allowlist_type("x64emu_t")
        .allowlist_type("siginfo_t")
        .allowlist_type("reg64_t")
        .allowlist_type("sse_regs_t")
        .allowlist_type("mmx87_regs_t")
        .allowlist_type("longdouble_t")
        .allowlist_type("x64flags_t")
        .allowlist_type("x87flags_t")
        .allowlist_type("x87control_t")
        .allowlist_type("mmxcontrol_t")
        // 这些成员只占位，shim 不解释其内容；保留尺寸与对齐即可固定后续偏移。
        .opaque_type("box64context_t")
        .opaque_type("siginfo_t")
        .opaque_type("JUMPBUFF")
        .opaque_type("tlsdatasize_t")
        .opaque_type("base_segment_t")
        .opaque_type("x64test_t")
        .opaque_type("forkpty_t")
        .opaque_type("emu_flags_t")
        // 位域联合体只按整字读写，不生成逐位访问器。
        .opaque_type("x64flags_t")
        .opaque_type("x87flags_t")
        .opaque_type("x87control_t")
        .opaque_type("mmxcontrol_t")
        // 转换按生成的字段偏移读取字节，不调用 C union 的访问器。
        .detect_include_paths(false)
        .derive_debug(false)
        .layout_tests(true)
        .use_core()
        .raw_line(
            "// 由 shim/tools/xta64-bindings 按 xta64 构建的 x64emu.c 编译命令生成，不要手改。",
        )
        .generate()
        .context("bindgen x64emu_t")?
        .to_string()
        // bindgen 为 1 字节对齐 union 生成的 repr(align(1)) 与其 packed 使用者
        // 在 Rust 中冲突；去掉它不改变该 union 的实际对齐。
        .replace("#[repr(align(1))]\n", "")
        // Box64 的 SSE union 含 u128，但 C 侧处于 pack(1)；bindgen 不会保留
        // 这个对齐，必须在生成结果中补回，否则 x64emu_t 的后续字段全部偏移。
        .replace(
            "#[repr(C)]\n#[derive(Copy, Clone)]\npub union sse_regs_t",
            "#[repr(C, packed)]\n#[derive(Copy, Clone)]\npub union sse_regs_t",
        );
    if check {
        let current =
            fs::read_to_string(output).with_context(|| format!("read {}", output.display()))?;
        ensure!(
            current == bindings,
            "{} 与 xta64 构建中的 x64emu_t 布局不一致，请重新生成",
            output.display()
        );
        return Ok(());
    }
    fs::write(output, bindings).with_context(|| format!("write {}", output.display()))
}

/// xta64 不构建 dynarec，Box64 的 CMake 因而不定义 ARM64，`isSimpleWrapper` 编译为恒 0。
/// shim 的 bridge 直接调用按 AAPCS64 传参，与 Box64 ARM64 dynarec 的 `call_n` 相同，
/// 所以用 wrapper.c 的真实编译命令加 `-DARM64` 预处理，取该函数中返回 1 的 wrapper；
/// 其余条件宏（NOALIGN、STATICBUILD）与 xta64 构建一致，清单中的符号都已定义。
fn wrappers(commands: &Path, output: &Path) -> Result<()> {
    let preprocessed = preprocess(commands, "/src/wrapped/generated/wrapper.c", &["-DARM64"])?;
    let start = preprocessed
        .find("int isSimpleWrapper(wrapper_t fun) {")
        .context("wrapper.c 中没有 isSimpleWrapper")?;
    let body = &preprocessed[start..];
    let body = &body[..body.find("\n}").context("isSimpleWrapper 没有结束")?];
    let names: Vec<&str> = body
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("if (fun == &")?
                .strip_suffix(") return 1;")
        })
        .collect();
    ensure!(
        !names.is_empty(),
        "isSimpleWrapper 中没有取值为 1 的 wrapper"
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
/// 包含顺序的翻译单元；输出不含 #include，bindgen 不需要宿主系统头文件。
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
