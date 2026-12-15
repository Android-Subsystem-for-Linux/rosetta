//! 使用 NDK libclang 与 Debian ARM64 sysroot 为 Box64 生成 Rust 绑定，
//! 并接入预生成的 `simple_wrappers.rs`（零 CMake / 零 Zig）。

use anyhow::{Context, Result};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn marker_dir(marker_var: &str) -> Result<PathBuf> {
    println!("cargo:rerun-if-env-changed={marker_var}");
    let marker = env::var_os(marker_var).with_context(|| format!("missing {marker_var}"))?;
    PathBuf::from(marker)
        .parent()
        .map(PathBuf::from)
        .with_context(|| format!("invalid marker path in {marker_var}"))
}

fn base_builder(
    target: &str,
    sysroot: &Path,
    box64_src: &Path,
    box64_gen: &Path,
) -> bindgen::Builder {
    let usr_include = sysroot.join("usr/include");
    bindgen::Builder::default()
        .clang_arg(format!("--target={target}"))
        .clang_arg(format!("--sysroot={}", sysroot.display()))
        .clang_arg("-std=gnu11")
        .clang_arg("-DCONFIG_64BIT")
        .clang_arg("-DNOGIT")
        .clang_arg("-D__GLIBC_MINOR__=37")
        .clang_arg(format!(
            "-isystem{}",
            usr_include.join("aarch64-linux-gnu").display()
        ))
        .clang_arg(format!("-isystem{}", usr_include.display()))
        .clang_arg(format!("-I{}", box64_src.join("src/include").display()))
        .clang_arg(format!("-I{}", box64_src.join("src").display()))
        .clang_arg(format!("-I{}", box64_src.join("src/emu").display()))
        .clang_arg(format!("-I{}", box64_gen.display()))
        .clang_arg(format!("-I{}", box64_gen.join("src").display()))
        .clang_arg(format!(
            "-I{}",
            box64_gen.join("src/wrapped/generated").display()
        ))
        .layout_tests(false)
}

fn write(builder: bindgen::Builder, output: PathBuf, what: &str) -> Result<()> {
    let bindings = builder
        .generate()
        .with_context(|| format!("bindgen {what}"))?;
    fs::write(&output, bindings.to_string()).with_context(|| format!("写入 {}", output.display()))
}

fn main() -> Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").context("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(env::var_os("OUT_DIR").context("OUT_DIR")?);
    let target = env::var("TARGET").context("TARGET")?;
    let sysroot = marker_dir("XTA64_SYSROOT_MARKER")?;
    let box64_src = marker_dir("BOX64_SRC_MARKER")?;
    let box64_gen = marker_dir("BOX64_GEN_MARKER")?;

    let api_builder = base_builder(&target, &sysroot, &box64_src, &box64_gen)
        .header_contents(
            "xta64_box64.h",
            r#"
#include <stdint.h>
#include <stdlib.h>
#include "debug.h"
#include "alternate.h"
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
        .allowlist_function("getAlternate")
        .allowlist_var("box64_wine")
        .allowlist_var("_FS")
        .allowlist_var("_RBX")
        .allowlist_var("_RSP")
        .allowlist_var("_RBP")
        .allowlist_var("_RSI")
        .allowlist_var("_RDI")
        .allowlist_var("box64env")
        .allowlist_var("LOG_DEBUG")
        .allowlist_var("X64_SIGTRAP")
        .allowlist_var("X64_SIGSEGV")
        .allowlist_var("X64_SIGFPE")
        .allowlist_var("X64_SIGILL")
        .allowlist_var("FPE_INTDIV");
    write(api_builder, out.join("box64_bindings.rs"), "Box64")?;

    let signals_interop = manifest.join("interop/signals.h");
    let signals_tu = box64_src.join("src/libtools/signals.c");
    let signals_builder = base_builder(&target, &sysroot, &box64_src, &box64_gen)
        .clang_arg("-include")
        .clang_arg(signals_interop.to_str().context("signals.h UTF-8")?)
        .header_contents(
            "xta64_renamed_signals.h",
            &format!("#include \"{}\"", signals_tu.display()),
        )
        .allowlist_function("xta64_box64_signal_handler")
        .allowlist_function("xta64_x64_signal_handler");
    write(
        signals_builder,
        out.join("signals_bindings.rs"),
        "signals.c",
    )?;

    let bridge_interop = manifest.join("interop/bridge.h");
    let bridge_tu = box64_src.join("src/tools/bridge.c");
    let bridge_builder = base_builder(&target, &sysroot, &box64_src, &box64_gen)
        .clang_arg("-include")
        .clang_arg(bridge_interop.to_str().context("bridge.h UTF-8")?)
        .header_contents(
            "xta64_renamed_bridge.h",
            &format!("#include \"{}\"", bridge_tu.display()),
        )
        .allowlist_type("bridge_t")
        .allowlist_function("xta64_free_bridge");
    write(bridge_builder, out.join("bridge_bindings.rs"), "bridge.c")?;

    let dynarec_interop = manifest.join("interop/dynarec.h");
    let dynarec_tu = box64_src.join("src/dynarec/dynarec.c");
    let dynarec_builder = base_builder(&target, &sysroot, &box64_src, &box64_gen)
        .clang_arg("-include")
        .clang_arg(dynarec_interop.to_str().context("dynarec.h UTF-8")?)
        .header_contents(
            "xta64_renamed_dynarec.h",
            &format!("#include \"{}\"", dynarec_tu.display()),
        )
        .allowlist_function("xta64_dyna_call");
    write(
        dynarec_builder,
        out.join("dynarec_bindings.rs"),
        "dynarec.c",
    )?;

    if env::var_os("CARGO_FEATURE_LOADER").is_some() {
        println!("cargo:rerun-if-env-changed=XTA64_SIMPLE_WRAPPERS_RS");
        let wrappers_src = PathBuf::from(
            env::var_os("XTA64_SIMPLE_WRAPPERS_RS")
                .context("XTA64_SIMPLE_WRAPPERS_RS must point to generated simple_wrappers.rs")?,
        );
        fs::copy(&wrappers_src, out.join("simple_wrappers.rs"))
            .with_context(|| format!("复制 {}", wrappers_src.display()))?;
    }

    println!("cargo:rerun-if-changed={}", signals_interop.display());
    println!("cargo:rerun-if-changed={}", bridge_interop.display());
    println!("cargo:rerun-if-changed={}", dynarec_interop.display());
    Ok(())
}
