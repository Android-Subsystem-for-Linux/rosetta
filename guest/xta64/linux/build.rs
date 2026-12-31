//! 使用 NDK libclang 与 Debian ARM64 sysroot 为 Box64 生成 Rust 绑定，
//! 并接入预生成的 `simple_wrappers.rs`（零 CMake / 零 Zig）。

use std::path::Path;
use std::{env, fs};

fn base_builder(
    target: &str,
    sysroot: &Path,
    multiarch: &str,
    box64_src: &Path,
    box64_gen: &Path,
) -> bindgen::Builder {
    rust_build_support::linux_sysroot_bindgen(sysroot, target, multiarch)
        .clang_arg("-std=gnu11")
        .clang_arg("-DCONFIG_64BIT")
        .clang_arg("-DBOX32")
        .clang_arg("-Wno-address-of-packed-member")
        .clang_arg("-DNOGIT")
        .clang_arg("-D__GLIBC_MINOR__=37")
        .clang_arg(format!("-I{}", box64_src.join("src/include").display()))
        .clang_arg(format!("-I{}", box64_src.join("src").display()))
        .clang_arg(format!("-I{}", box64_src.join("src/emu").display()))
        .clang_arg(format!("-I{}", box64_gen.display()))
        .clang_arg(format!("-I{}", box64_gen.join("src").display()))
        .clang_arg(format!(
            "-I{}",
            box64_gen.join("src/wrapped/generated").display()
        ))
        .clang_arg(format!(
            "-I{}",
            box64_gen.join("src/wrapped32/generated").display()
        ))
}

fn main() {
    let manifest = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let out = rust_build_support::out_dir();
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = rust_build_support::linux_multiarch();
    let sysroot = rust_build_support::marker_dir("XTA64_SYSROOT_MARKER");
    let box64_src = rust_build_support::marker_dir("BOX64_SRC_MARKER");
    let box64_gen = rust_build_support::marker_dir("BOX64_GEN_MARKER");

    let api_builder = base_builder(&target, &sysroot, multiarch, &box64_src, &box64_gen)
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
#include "sysinfo.h"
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
        .allowlist_type("sysinfo_t")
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
        .allowlist_function("GetSegmentBaseEmu")
        .allowlist_function("PrintfFtrace")
        .allowlist_function("getAlternate")
        .allowlist_var("box64_is32bits")
        .allowlist_var("box64_sysinfo")
        .allowlist_var("box64_wine")
        .allowlist_var("_ES")
        .allowlist_var("_CS")
        .allowlist_var("_SS")
        .allowlist_var("_DS")
        .allowlist_var("_FS")
        .allowlist_var("_GS")
        .allowlist_var("_RAX")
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
    rust_build_support::write_bindings(api_builder, "box64_bindings.rs", "Box64");

    let signals_interop = manifest.join("interop/signals.h");
    let signals_tu = box64_src.join("src/libtools/signals.c");
    let signal32_tu = box64_src.join("src/libtools/signal32.c");
    let bridge_interop = manifest.join("interop/bridge.h");
    let bridge_tu = box64_src.join("src/tools/bridge.c");
    let dynarec_interop = manifest.join("interop/dynarec.h");
    let dynarec_tu = box64_src.join("src/dynarec/dynarec.c");

    // `api_builder` runs first so libclang one-time global initialization finishes single-threaded.
    std::thread::scope(|scope| {
        let signals_interop_ref = signals_interop.as_path();
        let signals_tu_ref = signals_tu.as_path();
        let signal32_tu_ref = signal32_tu.as_path();
        let bridge_interop_ref = bridge_interop.as_path();
        let bridge_tu_ref = bridge_tu.as_path();
        let dynarec_interop_ref = dynarec_interop.as_path();
        let dynarec_tu_ref = dynarec_tu.as_path();
        let target_ref = target.as_str();
        let sysroot_ref = sysroot.as_path();
        let box64_src_ref = box64_src.as_path();
        let box64_gen_ref = box64_gen.as_path();

        let h_signals = scope.spawn(move || {
            let builder = base_builder(
                target_ref,
                sysroot_ref,
                multiarch,
                box64_src_ref,
                box64_gen_ref,
            )
            .clang_arg("-include")
            .clang_arg(signals_interop_ref.to_str().expect("signals.h UTF-8"))
            .header_contents(
                "xta64_renamed_signals.h",
                &format!("#include \"{}\"", signals_tu_ref.display()),
            )
            .allowlist_function("xta64_box64_signal_handler")
            .allowlist_function("xta64_x64_signal_handler");
            rust_build_support::write_bindings(builder, "signals_bindings.rs", "signals.c");
        });
        let h_signal32 = scope.spawn(move || {
            let builder = base_builder(
                target_ref,
                sysroot_ref,
                multiarch,
                box64_src_ref,
                box64_gen_ref,
            )
            .clang_arg("-include")
            .clang_arg(signals_interop_ref.to_str().expect("signals.h UTF-8"))
            .header_contents(
                "xta64_renamed_signal32.h",
                &format!("#include \"{}\"", signal32_tu_ref.display()),
            )
            .allowlist_function("xta64_x86_signal_handler");
            rust_build_support::write_bindings(builder, "signal32_bindings.rs", "signal32.c");
        });
        let h_bridge = scope.spawn(move || {
            let builder = base_builder(
                target_ref,
                sysroot_ref,
                multiarch,
                box64_src_ref,
                box64_gen_ref,
            )
            .clang_arg("-include")
            .clang_arg(bridge_interop_ref.to_str().expect("bridge.h UTF-8"))
            .header_contents(
                "xta64_renamed_bridge.h",
                &format!("#include \"{}\"", bridge_tu_ref.display()),
            )
            .allowlist_type("bridge_t")
            .allowlist_function("xta64_free_bridge");
            rust_build_support::write_bindings(builder, "bridge_bindings.rs", "bridge.c");
        });
        let h_dynarec = scope.spawn(move || {
            let builder = base_builder(
                target_ref,
                sysroot_ref,
                multiarch,
                box64_src_ref,
                box64_gen_ref,
            )
            .clang_arg("-include")
            .clang_arg(dynarec_interop_ref.to_str().expect("dynarec.h UTF-8"))
            .header_contents(
                "xta64_renamed_dynarec.h",
                &format!("#include \"{}\"", dynarec_tu_ref.display()),
            )
            .allowlist_function("xta64_dyna_call");
            rust_build_support::write_bindings(builder, "dynarec_bindings.rs", "dynarec.c");
        });
        for handle in [h_signals, h_signal32, h_bridge, h_dynarec] {
            handle.join().expect("bindgen worker thread panicked");
        }
    });

    if env::var_os("CARGO_FEATURE_LOADER").is_some() {
        let wrappers_src = rust_build_support::env_path("XTA64_SIMPLE_WRAPPERS_RS");
        let dst = out.join("simple_wrappers.rs");
        fs::copy(&wrappers_src, &dst).unwrap_or_else(|err| {
            panic!(
                "复制 {} 到 {}: {err}",
                wrappers_src.display(),
                dst.display()
            )
        });
    }

    println!("cargo:rerun-if-changed={}", signals_interop.display());
    println!("cargo:rerun-if-changed={}", bridge_interop.display());
    println!("cargo:rerun-if-changed={}", dynarec_interop.display());
}
