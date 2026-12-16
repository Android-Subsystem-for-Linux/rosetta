//! 从同一份 UAPI 生成 C 类型与 Go 的字节布局常量，Go 不声明第二份结构体。
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    mem::{offset_of, size_of},
    path::Path,
};

pub(super) fn header(output: &Path, src: Option<&Path>) -> Result<()> {
    let default_src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/shim-abi/src/lib.rs");
    let source = src.unwrap_or(&default_src);
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("SHIM_EXECUTION_H".into()),
        autogen_warning: Some(
            "/* 由 tools/xta64-bindings 从 contracts/shim-abi/src/lib.rs 生成，不要手改。 */"
                .into(),
        ),
        no_includes: true,
        sys_includes: vec!["stdint.h".into(), "stddef.h".into()],
        after_includes: Some(format!(
            "#define SHIM_ALIGNED(n) __attribute__((aligned(n)))\n\
             #define SHIM_PREPARE_EXECUTION {:#x}u",
            shim_abi::SHIM_PREPARE_EXECUTION
        )),
        layout: cbindgen::LayoutConfig {
            aligned_n: Some("SHIM_ALIGNED".into()),
            ..Default::default()
        },
        enumeration: cbindgen::EnumConfig {
            prefix_with_name: true,
            ..Default::default()
        },
        // 入口经映射的函数地址调用，没有导出函数引用这些类型，需要显式列出。
        export: cbindgen::ExportConfig {
            include: [
                "ExecutionRegisters",
                "ExecutionSegments",
                "ExecutionFloatingPoint",
                "ExecutionStateView",
                "ExecutionExit",
                "ExecutionEvent",
                "ExecutionBridge",
                "ExecutionBridgeCache",
                "ExecutionConfig",
            ]
            .map(str::to_owned)
            .to_vec(),
            ..Default::default()
        },
        ..Default::default()
    };
    let bindings = cbindgen::Builder::new()
        .with_config(config)
        .with_src(source)
        .generate()
        .with_context(|| format!("cbindgen {}", source.display()))?;
    write_bindings(&bindings, output)
}

pub(super) fn go(output: &Path) -> Result<()> {
    use shim_abi::*;
    let constants = [
        ("PrepareExecution", SHIM_PREPARE_EXECUTION as u64),
        ("ConfigSize", size_of::<ExecutionConfig>() as u64),
        ("ConfigISA", offset_of!(ExecutionConfig, isa) as u64),
        (
            "ConfigNaNMode",
            offset_of!(ExecutionConfig, nan_mode) as u64,
        ),
        (
            "ConfigRoundMode",
            offset_of!(ExecutionConfig, round_mode) as u64,
        ),
        (
            "ConfigBridgeCache",
            offset_of!(ExecutionConfig, bridge_cache) as u64,
        ),
        (
            "ConfigSyscallMap",
            offset_of!(ExecutionConfig, syscall_map) as u64,
        ),
        ("SyscallSlots", EXECUTION_SYSCALL_SLOTS as u64),
        ("SyscallMax", EXECUTION_SYSCALL_MAX as u64),
        ("BridgeCacheSize", size_of::<ExecutionBridgeCache>() as u64),
        ("ISAX64", EXECUTION_ISA_X64 as u64),
        ("NaNModes", EXECUTION_NAN_MODES as u64),
        ("RoundModes", EXECUTION_ROUND_MODES as u64),
        ("ImageSize", EXECUTION_IMAGE_SIZE as u64),
        ("ImageConfig", EXECUTION_CONFIG as u64),
    ];
    let mut text = String::from(
        "// Code generated from contracts/shim-abi/src/lib.rs by xta64-bindings; DO NOT EDIT.\n\n\
         package shim\n\nconst (\n",
    );
    let width = constants.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (name, value) in constants {
        text.push_str(&format!("\t{name:<width$} = {value}\n"));
    }
    text.push_str(")\n");
    write_file(output, text.as_bytes())
}

pub(super) fn xta64_ffi(exports_rs: &Path, interop_signals: &Path, out_dir: &Path) -> Result<()> {
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("XTA64_FFI_H".into()),
        autogen_warning: Some(
            "/* 由 xta64 的 cbindgen 从 src/exports.rs 生成，不要手改。 */".into(),
        ),
        sys_includes: vec!["stdint.h".into()],
        export: cbindgen::ExportConfig {
            include: ["Run", "DynaCall", "FreeBridge", "running32bits"]
                .map(str::to_owned)
                .to_vec(),
            ..Default::default()
        },
        ..Default::default()
    };
    let bindings = cbindgen::Builder::new()
        .with_config(config)
        .with_src(exports_rs)
        .generate()
        .with_context(|| format!("cbindgen {}", exports_rs.display()))?;
    write_bindings(&bindings, &out_dir.join("xta64_ffi.h"))?;

    let check = "/* 由 xta64 的构建生成：Rust 导出给 Box64 的 C 签名必须与 Box64 的声明一致。 */\n\
         #include <stdint.h>\n\
         #include \"XTA64_INTEROP_HEADER\"\n\
         #include \"box64cpu.h\"\n\
         #include \"alternate.h\"\n\
         #include \"bridge.h\"\n\
         #include \"xta64_ffi.h\"\n\n\
         static int (*const xta64_run_signature)(x64emu_t*, int) = Run;\n\
         static void (*const xta64_dyna_call_signature)(x64emu_t*, uintptr_t, int) = DynaCall;\n\
         static void* (*const xta64_get_alternate_signature)(void*) = getAlternate;\n\
         static void (*const xta64_free_bridge_signature)(bridge_t**) = FreeBridge;\n\
         static int* const xta64_running32bits_signature = &running32bits;\n\
         static void (*const xta64_box64_signal_signature)(int32_t, siginfo_t*, void*) =\n\
             my_box64signalhandler;\n\
         static void (*const xta64_x64_signal_signature)(int32_t, siginfo_t*, void*) =\n\
             my_sigactionhandler;\n\n\
         void xta64_abi_check(void)\n\
         {\n\
             (void)xta64_run_signature;\n\
             (void)xta64_dyna_call_signature;\n\
             (void)xta64_get_alternate_signature;\n\
             (void)xta64_free_bridge_signature;\n\
             (void)xta64_running32bits_signature;\n\
             (void)xta64_box64_signal_signature;\n\
             (void)xta64_x64_signal_signature;\n\
         }\n";
    let signals_header = interop_signals
        .to_str()
        .context("interop signals header path must be valid UTF-8")?;
    write_file(
        &out_dir.join("xta64_abi_check.c"),
        check
            .replace("XTA64_INTEROP_HEADER", signals_header)
            .as_bytes(),
    )
}

fn write_bindings(bindings: &cbindgen::Bindings, output: &Path) -> Result<()> {
    let mut buf = Vec::new();
    bindings.write(&mut buf);
    ensure!(
        !buf.is_empty(),
        "cbindgen produced empty output for {}",
        output.display()
    );
    write_file(output, &buf)
}

fn write_file(output: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    }
    fs::write(output, content).with_context(|| format!("write {}", output.display()))
}
