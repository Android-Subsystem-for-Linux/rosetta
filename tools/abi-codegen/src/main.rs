//! 从 `contracts/abi/{shim,kms,input}` 的单源 Rust 定义生成 Go 协议常量与布局偏移，
//! 供 `runtime/sentry/go` 的设备驱动在编译期直接消费，消除跨语言手写重复与偏移漂移。

mod kms;

use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    io::Write,
    mem::{offset_of, size_of},
    path::Path,
    process::{Command, Stdio},
};

const USAGE: &str = "usage: abi-codegen shim-go|kms-go|input-go OUTPUT.go";

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["shim-go", out] => emit_shim_go(Path::new(out)),
        ["kms-go", out] => kms::emit_kms_go(Path::new(out)),
        ["input-go", out] => emit_input_go(Path::new(out)),
        _ => bail!(USAGE),
    }
}

fn emit_shim_go(output: &Path) -> Result<()> {
    use asl_abi_shim::*;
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
            "ConfigNativeCodeBitmap",
            offset_of!(ExecutionConfig, native_code_bitmap) as u64,
        ),
        (
            "ConfigSyscallMap",
            offset_of!(ExecutionConfig, syscall_map) as u64,
        ),
        ("SyscallSlots", EXECUTION_SYSCALL_SLOTS as u64),
        ("SyscallMax", EXECUTION_SYSCALL_MAX as u64),
        ("BridgeCacheSize", size_of::<ExecutionBridgeCache>() as u64),
        ("BridgeCacheAlign", EXECUTION_BRIDGE_CACHE_ALIGN as u64),
        (
            "NativeCodeBitmapAlign",
            EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64,
        ),
        ("ISAX64", EXECUTION_ISA_X64 as u64),
        ("ISAX86", EXECUTION_ISA_X86 as u64),
        ("ISAMask", EXECUTION_ISA_MASK as u64),
        ("NaNModes", EXECUTION_NAN_MODES as u64),
        ("RoundModes", EXECUTION_ROUND_MODES as u64),
        ("ImageSize", EXECUTION_IMAGE_SIZE as u64),
        ("ImageConfig", EXECUTION_CONFIG as u64),
    ];
    emit_go_constants(
        "contracts/abi/rust/shim/src/lib.rs",
        "xta64",
        &constants,
        output,
    )
}

fn emit_input_go(output: &Path) -> Result<()> {
    use asl_abi_input::*;
    let constants = [
        ("NumDevices", NUM_DEVICES as u64),
        ("DevTouch", DEV_TOUCH as u64),
        ("DevKeyboard", DEV_KEYBOARD as u64),
        ("DevRelMouse", DEV_REL_MOUSE as u64),
        ("DevAbsMouse", DEV_ABS_MOUSE as u64),
        ("PacketDevGeometry", DEV_GEOMETRY as u64),
        ("inputPacketHeaderBytes", PACKET_HEADER_BYTES as u64),
        ("inputEventWireBytes", EVENT_SIZE_BYTES as u64),
        ("inputGeometryPacketBytes", GEOMETRY_PACKET_BYTES as u64),
        ("inputMaxEventsPerPacket", MAX_EVENTS_PER_PACKET as u64),
        ("absCoordMax", ABS_MAX as u64),
        ("mtMaxSlots", MAX_TOUCH_SLOTS as u64),
        (
            "inputGeomOffWidthMM",
            offset_of!(GeometryPacket, width_mm) as u64,
        ),
        (
            "inputGeomOffHeightMM",
            offset_of!(GeometryPacket, height_mm) as u64,
        ),
        ("inputEvtOffSec", offset_of!(InputEventWire, sec) as u64),
        ("inputEvtOffUsec", offset_of!(InputEventWire, usec) as u64),
        (
            "inputEvtOffType",
            offset_of!(InputEventWire, ev_type) as u64,
        ),
        ("inputEvtOffCode", offset_of!(InputEventWire, code) as u64),
        ("inputEvtOffValue", offset_of!(InputEventWire, value) as u64),
    ];
    emit_go_constants(
        "contracts/abi/rust/input/src/lib.rs",
        "vinput",
        &constants,
        output,
    )
}

pub(crate) fn emit_go_constants(
    source: &str,
    package: &str,
    constants: &[(&str, u64)],
    output: &Path,
) -> Result<()> {
    let mut text = format!(
        "// Code generated from {source} by tools/abi-codegen; DO NOT EDIT.\n\n\
         package {package}\n\nconst (\n"
    );
    for &(name, value) in constants {
        text.push_str(&format!("\t{name} = {value}\n"));
    }
    text.push_str(")\n");

    let formatted = match env::var_os("GOFMT") {
        Some(gofmt) => run_gofmt(&gofmt, text.as_bytes())?,
        None => text.into_bytes(),
    };

    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    }
    fs::write(output, &formatted).with_context(|| format!("write {}", output.display()))
}

fn run_gofmt(gofmt: &std::ffi::OsStr, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new(gofmt)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn gofmt")?;
    child
        .stdin
        .take()
        .context("gofmt stdin")?
        .write_all(input)
        .context("write gofmt stdin")?;
    let out = child.wait_with_output().context("wait gofmt")?;
    if !out.status.success() {
        bail!(
            "gofmt failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(out.stdout)
}
