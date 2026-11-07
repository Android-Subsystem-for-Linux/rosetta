//! 从同一份 UAPI 生成 C 类型与 Go 的字节布局常量，Go 不声明第二份结构体。
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    mem::{offset_of, size_of},
    path::Path,
};

#[allow(dead_code)] // 生成器只取尺寸与偏移；类型的实际使用者是 xta64 和 shim。
#[path = "../../../abi/execution.rs"]
mod abi;

pub(super) fn header(output: &Path) -> Result<()> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../abi/execution.rs");
    let config = cbindgen::Config {
        language: cbindgen::Language::C,
        include_guard: Some("SHIM_EXECUTION_H".into()),
        autogen_warning: Some(
            "/* 由 shim/tools/xta64-bindings 从 shim/abi/execution.rs 生成，不要手改。 */".into(),
        ),
        no_includes: true,
        sys_includes: vec!["stdint.h".into(), "stddef.h".into()],
        after_includes: Some("#define SHIM_ALIGNED(n) __attribute__((aligned(n)))".into()),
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
        .with_src(&source)
        .generate()
        .with_context(|| format!("cbindgen {}", source.display()))?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    bindings.write_to_file(output);
    Ok(())
}

/// `check` 只核对已提交的文件与当前 ABI 一致，不改写它。
pub(super) fn go(output: &Path, check: bool) -> Result<()> {
    use abi::*;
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
        ("BridgeCacheSize", size_of::<ExecutionBridgeCache>() as u64),
        ("ISAX64", EXECUTION_ISA_X64 as u64),
        ("NaNModes", EXECUTION_NAN_MODES as u64),
        ("RoundModes", EXECUTION_ROUND_MODES as u64),
        ("ImageSize", EXECUTION_IMAGE_SIZE as u64),
        ("ImageConfig", EXECUTION_CONFIG as u64),
        ("ResourceImage", EXECUTION_RESOURCE_IMAGE as u64),
    ];
    let mut text = String::from(
        "// Code generated from shim/abi/execution.rs by xta64-bindings; DO NOT EDIT.\n\n\
         //go:generate cargo run --quiet --locked --manifest-path ../../../../../shim/tools/xta64-bindings/Cargo.toml -- go abi_generated.go\n\n\
         package shim\n\nconst (\n",
    );
    for (name, value) in constants {
        text.push_str(&format!("\t{name} = {value}\n"));
    }
    text.push_str(")\n");
    let mut gofmt = std::process::Command::new("gofmt")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("spawn gofmt")?;
    std::io::Write::write_all(
        &mut gofmt.stdin.take().context("gofmt stdin")?,
        text.as_bytes(),
    )?;
    let formatted = gofmt.wait_with_output()?;
    ensure!(formatted.status.success(), "format generated Go binding");
    if check {
        let current = fs::read(output).with_context(|| format!("read {}", output.display()))?;
        ensure!(
            current == formatted.stdout,
            "{} 与 shim/abi/execution.rs 不一致，请重新生成",
            output.display()
        );
        return Ok(());
    }
    fs::write(output, formatted.stdout).with_context(|| format!("write {}", output.display()))
}
