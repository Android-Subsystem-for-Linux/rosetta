//! 使用 NDK libclang 为 `interop/wine_imports.h` 生成无 CRT / 无 `raw-dylib` 的 Rust FFI 绑定。

use std::env;

fn main() {
    let manifest = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let header = manifest.join("interop/wine_imports.h");
    let target = env::var("TARGET").expect("TARGET");
    let is_windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");

    if !is_windows {
        // 宿主与 Linux 探针目标不链接 Windows PE 导入库，仅写入空占位文件。
        let out = rust_build_support::out_dir().join("wine_imports.rs");
        std::fs::write(&out, "").unwrap_or_else(|err| panic!("write {}: {err}", out.display()));
        return;
    }

    let clang_target = match target.as_str() {
        "arm64ec-pc-windows-msvc" => "arm64ec-pc-windows-msvc",
        "aarch64-pc-windows-msvc" => "aarch64-pc-windows-msvc",
        other => other,
    };

    let builder = bindgen::Builder::default()
        .header(header.to_str().expect("wine_imports.h UTF-8"))
        .use_core()
        .detect_include_paths(false)
        .layout_tests(false)
        .generate_comments(false)
        .clang_arg(format!("--target={clang_target}"))
        .clang_arg("-ffreestanding")
        .override_abi(bindgen::Abi::System, ".*")
        .allowlist_function("KiUserExceptionDispatcher")
        .allowlist_function("NtAllocateVirtualMemory")
        .allowlist_function("NtContinue")
        .allowlist_function("NtFreeVirtualMemory")
        .allowlist_function("NtProtectVirtualMemory")
        .allowlist_function("NtQueryInformationThread")
        .allowlist_function("NtRaiseException")
        .allowlist_function("NtSetInformationThread")
        .allowlist_function("RtlCaptureContext")
        .allowlist_function("RtlRaiseException")
        .allowlist_function("RtlWow64GetCurrentCpuArea")
        .allowlist_function("Wow64SystemServiceEx")
        .allowlist_function("Wow64RaiseException")
        .allowlist_var("__imp___wine_unix_call_dispatcher");

    rust_build_support::write_bindings(builder, "wine_imports.rs", "wine_imports.h");
    println!("cargo:rerun-if-changed={}", header.display());
}
