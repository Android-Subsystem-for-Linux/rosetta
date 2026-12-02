//! 由 Box64 的真实头文件与翻译单元生成 Rust 绑定；Rust 导出的 C 头由 cbindgen 生成，
//! 并在 Box64 的编译单元里做签名核对。wrapper 清单取自 wrapper.c 的实际编译命令。

use crate::box64::Prepared;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn c_header(manifest: &Path, out: &Path) -> Result<()> {
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("XTA64_FFI_H".into()),
        autogen_warning: Some(
            "/* 由 xta64 的 cbindgen 从 src/exports.rs 生成，不要手改。 */".into(),
        ),
        sys_includes: vec!["stdint.h".into()],
        export: cbindgen::ExportConfig {
            include: ["Run", "FreeBridge", "running32bits"]
                .map(str::to_owned)
                .to_vec(),
            ..Default::default()
        },
        ..Default::default()
    };
    let source = manifest.join("src/exports.rs");
    cbindgen::Builder::new()
        .with_config(config)
        .with_src(&source)
        .generate()
        .with_context(|| format!("cbindgen {}", source.display()))?
        .write_to_file(out.join("xta64_ffi.h"));

    let interop = manifest.join("interop/signals.h");
    let check = "/* 由 xta64 的构建生成：Rust 导出给 Box64 的 C 签名必须与 Box64 的声明一致。 */\n\
         #include <stdint.h>\n\
         #include \"XTA64_INTEROP_HEADER\"\n\
         #include \"box64cpu.h\"\n\
         #include \"bridge.h\"\n\
         #include \"xta64_ffi.h\"\n\n\
         static int (*const xta64_run_signature)(x64emu_t*, int) = Run;\n\
         static void (*const xta64_free_bridge_signature)(bridge_t**) = FreeBridge;\n\
         static int* const xta64_running32bits_signature = &running32bits;\n\
         static void (*const xta64_box64_signal_signature)(int32_t, siginfo_t*, void*) =\n\
             my_box64signalhandler;\n\
         static void (*const xta64_x64_signal_signature)(int32_t, siginfo_t*, void*) =\n\
             my_sigactionhandler;\n\n\
         void xta64_abi_check(void)\n\
         {\n\
             (void)xta64_run_signature;\n\
             (void)xta64_free_bridge_signature;\n\
             (void)xta64_running32bits_signature;\n\
             (void)xta64_box64_signal_signature;\n\
             (void)xta64_x64_signal_signature;\n\
         }\n";
    fs::write(
        out.join("xta64_abi_check.c"),
        check.replace("XTA64_INTEROP_HEADER", &interop.display().to_string()),
    )?;
    Ok(())
}

pub fn rust_bindings(out: &Path, prepared: &Prepared) -> Result<()> {
    let commands = compile_commands(prepared.compile_commands())?;
    let api = find(&commands, "/src/main.c")?;
    let target = compile_target(api)?;
    let includes = zig_include_paths(out, &target)?;
    let mut api_builder = builder(&includes, api)?;
    api_builder = api_builder
        .header_contents(
            "xta64_box64.h",
            r#"
#include <stdint.h>
#include <stdlib.h>
#include "debug.h"
#include "emit_signals.h"
#include "os.h"
#include "regs.h"
#include "x64_signals.h"
#include "x64emu.h"
#include "x64run_private.h"
#include "bridge.h"
#include "tools/bridge_private.h"
#include "wrapper.h"
"#,
        )
        .allowlist_type("x64emu_t")
        .allowlist_type("box64env_t")
        .allowlist_type("onebridge_t")
        .allowlist_type("wrapper_t")
        .allowlist_function("CheckExec")
        .allowlist_function("EmuX64Syscall")
        .allowlist_function("EmuX86Syscall")
        .allowlist_function("EmuInt3")
        .allowlist_function("EmitSignal")
        .allowlist_function("EmitDiv0")
        .allowlist_function("EmitInterruption")
        .allowlist_function("UnimpOpcode")
        .allowlist_function("EmuFork")
        .allowlist_function("IsBridgeSignature")
        .allowlist_function("UpdateFlags")
        .allowlist_function("PrintfFtrace")
        .allowlist_var("box64_wine")
        .allowlist_var("_FS")
        .allowlist_var("box64env")
        .allowlist_var("LOG_DEBUG")
        .allowlist_var("X64_SIGTRAP")
        .allowlist_var("X64_SIGSEGV")
        .allowlist_var("X64_SIGFPE")
        .allowlist_var("X64_SIGILL")
        .allowlist_var("FPE_INTDIV");
    write(api_builder, out.join("box64_bindings.rs"), "Box64")?;

    for (tu, allows, file) in [
        (
            "/src/libtools/signals.c",
            &["xta64_box64_signal_handler", "xta64_x64_signal_handler"][..],
            "signals_bindings.rs",
        ),
        (
            "/src/tools/bridge.c",
            &["xta64_free_bridge"][..],
            "bridge_bindings.rs",
        ),
    ] {
        let command = find(&commands, tu)?;
        let mut builder = builder(&includes, command)?
            .header_contents(
                "xta64_renamed.h",
                &format!("#include \"{}\"", command.file.display()),
            )
            .allowlist_type("bridge_t");
        for allow in allows {
            builder = builder.allowlist_function(*allow);
        }
        write(builder, out.join(file), tu)?;
    }

    let wrappers = simple_wrappers(&commands)?;
    fs::write(out.join("simple_wrappers.rs"), wrappers)?;

    Ok(())
}

fn builder(includes: &[String], command: &CommandLine) -> Result<bindgen::Builder> {
    let target = compile_target(command)?;
    let mut builder = bindgen::Builder::default()
        .clang_arg(format!("--target={}", target_base(&target)))
        .clang_arg("-DCONFIG_64BIT")
        .clang_arg("-DNOGIT")
        .layout_tests(false);
    // Zig cc 按目标 glibc 版本传入；libclang 需要同样的版本宏才能读 threads.h。
    if let Some(minor) = glibc_minor(&target) {
        builder = builder.clang_arg(format!("-D__GLIBC_MINOR__={minor}"));
    }
    for include in includes {
        builder = builder.clang_arg(format!("-I{include}"));
    }
    for argument in clang_arguments(command) {
        builder = builder.clang_arg(argument);
    }
    if let Some(emu) = command
        .file
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "src"))
    {
        builder = builder.clang_arg(format!("-I{}", emu.join("emu").display()));
    }
    Ok(builder)
}

fn write(builder: bindgen::Builder, output: PathBuf, what: &str) -> Result<()> {
    let bindings = builder
        .generate()
        .with_context(|| format!("bindgen {what}"))?;
    fs::write(&output, bindings.to_string()).with_context(|| format!("写入 {}", output.display()))
}

fn compile_commands(path: &Path) -> Result<Vec<CommandLine>> {
    let entries: Vec<serde_json::Value> = serde_json::from_slice(
        &fs::read(path).with_context(|| format!("读取 {}", path.display()))?,
    )
    .with_context(|| format!("解析 {}", path.display()))?;
    let mut commands = Vec::new();
    for entry in entries {
        let file = PathBuf::from(entry["file"].as_str().context("compile command file")?);
        let directory = PathBuf::from(
            entry["directory"]
                .as_str()
                .context("compile command directory")?,
        );
        let arguments = match (&entry["arguments"], entry["command"].as_str()) {
            (serde_json::Value::Array(values), _) => values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .context("compile command argument")
                })
                .collect::<Result<Vec<_>>>()?,
            (_, Some(command)) => shlex::split(command).context("拆分 compile command")?,
            _ => bail!("compile command for {} is missing", file.display()),
        };
        commands.push(CommandLine {
            file,
            directory,
            arguments,
        });
    }
    Ok(commands)
}

fn find<'a>(commands: &'a [CommandLine], suffix: &str) -> Result<&'a CommandLine> {
    commands
        .iter()
        .find(|command| command.file.to_string_lossy().ends_with(suffix))
        .with_context(|| format!("compile_commands.json 中没有 {suffix}"))
}

fn clang_arguments(command: &CommandLine) -> Vec<String> {
    let mut words = command.arguments.iter();
    let _compiler = words.next();
    let mut arguments = Vec::new();
    while let Some(word) = words.next() {
        match word.as_str() {
            "cc" => {}
            "-include" => {
                arguments.push(word.clone());
                if let Some(value) = words.next() {
                    arguments.push(value.clone());
                }
            }
            "-target" | "-o" => {
                words.next();
            }
            "-c" => {}
            _ if word.starts_with("-target") => {}
            _ if word.starts_with("-W")
                || word.starts_with("-O")
                || word.starts_with("-fvisibility")
                || word == "-g"
                || word == "-DNDEBUG"
                || word == "-funwind-tables" => {}
            _ if Path::new(word) == command.file => {}
            _ => arguments.push(word.clone()),
        }
    }
    arguments
}

/// compile_commands.json 中 `-target` 的完整值，例如 `aarch64-linux-gnu.2.38`。
fn compile_target(command: &CommandLine) -> Result<String> {
    command
        .arguments
        .windows(2)
        .find(|words| words[0] == "-target")
        .map(|words| words[1].clone())
        .context("编译命令缺少 -target")
}

/// Zig 的目标是 `arch-os-abi.MAJOR.MINOR`；基础三元组与 glibc 版本分开传。
fn split_glibc(target: &str) -> Option<(&str, &str)> {
    let (rest, minor) = target.rsplit_once('.')?;
    if !minor.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (base, major) = rest.rsplit_once('.')?;
    if !major.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((base, minor))
}

fn target_base(target: &str) -> &str {
    split_glibc(target).map(|(base, _)| base).unwrap_or(target)
}

fn glibc_minor(target: &str) -> Option<&str> {
    split_glibc(target).map(|(_, minor)| minor)
}

fn zig_include_paths(out: &Path, target: &str) -> Result<Vec<String>> {
    let empty = out.join("zig_probe_empty.c");
    fs::write(&empty, "").with_context(|| format!("写入 {}", empty.display()))?;
    let zig = env::var_os("XTA64_ZIG").unwrap_or_else(|| "zig".into());
    let output = Command::new(zig)
        .args(["cc", "-target", target, "-E", "-v", "-x", "c"])
        .arg(&empty)
        .output()
        .context("运行 zig cc；构建 xta64 需要 Zig")?;
    ensure!(
        output.status.success(),
        "zig cc -E -v 失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).context("zig 输出不是 UTF-8")?;
    let mut paths = Vec::new();
    let mut inside = false;
    for line in stderr.lines() {
        if line.contains("#include <...> search starts here:") {
            inside = true;
            continue;
        }
        if line.contains("End of search list.") {
            break;
        }
        if inside {
            let path = line.trim();
            if Path::new(path).is_absolute() {
                paths.push(path.to_owned());
            }
        }
    }
    ensure!(!paths.is_empty(), "未能从 zig cc 取得系统头文件搜索路径");
    Ok(paths)
}

fn simple_wrappers(commands: &[CommandLine]) -> Result<String> {
    let command = find(commands, "/src/wrapped/generated/wrapper.c")?;
    let mut words = command.arguments.iter();
    let compiler = words.next().context("wrapper.c 编译命令为空")?;
    let mut arguments: Vec<String> = Vec::new();
    let mut skip = false;
    for word in words {
        if skip {
            skip = false;
            continue;
        }
        match word.as_str() {
            "-o" => skip = true,
            "-c" => {}
            _ => arguments.push(word.clone()),
        }
    }
    let output = Command::new(compiler)
        .args(&arguments)
        .args(["-DARM64", "-E", "-P"])
        .current_dir(&command.directory)
        .output()
        .with_context(|| format!("预处理 {}", command.file.display()))?;
    ensure!(
        output.status.success(),
        "预处理 wrapper.c 失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).context("wrapper.c 预处理输出不是 UTF-8")?;
    let start = text
        .find("int isSimpleWrapper(wrapper_t fun) {")
        .context("wrapper.c 中没有 isSimpleWrapper")?;
    let body = &text[start..];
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
            names.push(name.to_owned());
        }
    }
    ensure!(
        !names.is_empty(),
        "isSimpleWrapper 中没有可直接调用的 wrapper"
    );

    let mut text = String::from(
        "/* 由 xta64 的构建按 wrapper.c 的实际编译命令加 ARM64 生成，不要手改。 */\n\
         #[allow(non_snake_case, clippy::all)]\n\
         unsafe extern \"C\" {\n",
    );
    for name in &names {
        text.push_str(&format!("    fn {name}(emu: *mut x64emu_t, fnc: usize);\n"));
    }
    text.push_str("}\n\n");
    text.push_str(&format!(
        "#[allow(clippy::all)]\npub static SIMPLE_WRAPPERS: [wrapper_t; {}] = [\n",
        names.len()
    ));
    for name in &names {
        text.push_str(&format!("    Some({name}),\n"));
    }
    text.push_str("];\n");
    Ok(text)
}

struct CommandLine {
    file: PathBuf,
    directory: PathBuf,
    arguments: Vec<String>,
}
