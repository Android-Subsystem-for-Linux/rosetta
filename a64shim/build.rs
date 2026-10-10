use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let sysmsg_header = root.join("abi/gvisor/sysmsg_abi.h");
    let sysmsg_include = root.join("abi/gvisor");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    // 发射器与私有执行 ABI 的内容身份,不是格式版本或迁移分支。相关源码
    // 任何改动都得到新的缓存 group;子目录(如 translate/block)一并计入。
    let mut compiler = xxhash_rust::xxh3::Xxh3::new();
    let mut paths = Vec::new();
    for directory in ["src/isa", "src/translate", "src/abi"] {
        collect_sources(&root.join(directory), &mut paths);
    }
    paths.sort();
    for path in paths {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path.strip_prefix(&root).expect("源码位于 crate 内");
        compiler.update(relative.as_os_str().as_encoded_bytes());
        compiler.update(&std::fs::read(&path).expect("编译器源码内容"));
    }
    for name in [
        "src/arena/table.rs",
        "src/runtime/asm.rs",
        "src/runtime/cache.rs",
    ] {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        compiler.update(name.as_bytes());
        compiler.update(&std::fs::read(path).expect("缓存发射协议源码"));
    }
    println!(
        "cargo:rustc-env=A64_COMPILER_FINGERPRINT={:032x}",
        compiler.digest128()
    );

    println!("cargo:rerun-if-changed={}", sysmsg_header.display());
    println!(
        "cargo:rerun-if-changed={}",
        sysmsg_include.join("context_queue.h").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        sysmsg_include.join("syscall_message.h").display()
    );
    let target_android = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let sdk = std::process::Command::new("xcrun")
            .args(["--sdk", "macosx", "--show-sdk-path"])
            .output()
            .expect("查找 macOS SDK");
        assert!(sdk.status.success(), "查找 macOS SDK 失败");
        let sdk = String::from_utf8(sdk.stdout).expect("SDK 路径为 UTF-8");
        bindgen::Builder::default()
            .header_contents(
                "rosetta_apple_cache.h",
                "#include <libkern/OSCacheControl.h>\n",
            )
            .clang_args(["-isysroot", sdk.trim()])
            .allowlist_function("sys_icache_invalidate")
            .allowlist_function("sys_dcache_flush")
            .generate()
            .expect("从 Apple SDK 生成缓存维护 FFI")
            .write_to_file(out.join("ffi_apple_cache.rs"))
            .expect("写入 Apple 缓存 FFI");
    }
    // 宿主只编译纯译码/缓存模块,不把 Android 信号 ABI 带入宿主。
    if !target_android {
        return;
    }
    let schemas = root.join("../proto/src/main/proto");
    let executor_schema = schemas.join("rosetta/hosted/executor.proto");
    println!("cargo:rerun-if-changed={}", executor_schema.display());
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("protobuf compiler"))
        .compile_protos(&[executor_schema], &[schemas])
        .expect("generate shared executor messages");
    let ndk = env::var_os("ANDROID_NDK").map(PathBuf::from).or_else(|| {
        env::var_os("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER")
            .map(PathBuf::from)
            .and_then(|linker| {
                linker
                    .ancestors()
                    .find(|path| path.join("build/cmake/android.toolchain.cmake").exists())
                    .map(PathBuf::from)
            })
    });
    let prebuilt = ndk.as_ref().map(|ndk| {
        std::fs::read_dir(ndk.join("toolchains/llvm/prebuilt"))
            .expect("NDK prebuilt 目录")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.join("sysroot/usr/include/stdint.h").exists())
            .expect("NDK 主机工具链")
    });
    if target_android {
        let prebuilt = prebuilt
            .as_ref()
            .expect("Android 构建须显式设置 ANDROID_NDK");
        let clang_root = prebuilt.join("lib/clang");
        let builtins = std::fs::read_dir(&clang_root)
            .expect("NDK Clang 目录")
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("lib/linux"))
            .find(|path| path.join("libclang_rt.builtins-aarch64-android.a").exists())
            .expect("NDK arm64 compiler-rt builtins");
        println!("cargo:rustc-link-search=native={}", builtins.display());
        println!("cargo:rustc-link-lib=static=clang_rt.builtins-aarch64-android");
        for lib in ["log", "dl", "m"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }

    let mut clang_args = vec!["--target=aarch64-linux-android26".to_owned()];
    if let Some(prebuilt) = prebuilt {
        clang_args.push(format!("--sysroot={}", prebuilt.join("sysroot").display()));
    }

    let mut sysmsg_args = vec![format!("-I{}", sysmsg_include.display())];
    sysmsg_args.extend(clang_args.clone());
    bindgen::Builder::default()
        .header_contents(
            "rosetta_sysmsg_bindings.h",
            "#include \"sysmsg_abi.h\"\n#include \"context_queue.h\"\n#include \"syscall_message.h\"\n",
        )
        .clang_args(sysmsg_args)
        .allowlist_type("sysmsg")
        .allowlist_type("thread_context")
        .allowlist_type("arch_state")
        .allowlist_type("context_state")
        .allowlist_type("thread_state")
        .allowlist_type("context_queue")
        .allowlist_type("syscall_sentry_message")
        .allowlist_type("syscall_stub_message")
        .allowlist_var("ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT")
        .allowlist_var("MAX_GUEST_CONTEXTS")
        .allowlist_var("MAX_CONTEXT_QUEUE_ENTRIES")
        .allowlist_var("INVALID_CONTEXT_ID")
        .allowlist_var("INVALID_THREAD_ID")
        .generate()
        .expect("从上游 systrap 头文件生成协议 FFI")
        .write_to_file(out.join("ffi_sysmsg.rs"))
        .expect("写入 systrap FFI 生成件");

    // ndk 0.9 has no safe wrappers for these bionic APIs. Its companion
    // ndk-sys 0.6 already provides signal frames/handling and pread; generate
    // only missing declarations and the dynamically resolved function types.
    bindgen::Builder::default()
        .header_contents(
            "rosetta_bionic_extensions.h",
            "#define _GNU_SOURCE 1\n#include <signal.h>\n#include <sys/uio.h>\ntypedef int (*a64_sigaction_fn)(int, const struct sigaction *, struct sigaction *);\ntypedef int (*a64_probe_go_fn)(void);\n",
        )
        .clang_args(clang_args)
        .allowlist_recursively(false)
        .blocklist_type("sigaction|iovec")
        .raw_line("use ndk_sys::{sigaction, iovec, pid_t};")
        .allowlist_type("a64_sigaction_fn")
        .allowlist_type("a64_probe_go_fn")
        .allowlist_function("process_vm_readv")
        .generate()
        .expect("从 NDK 头文件生成未覆盖的 bionic FFI")
        .write_to_file(out.join("ffi_bionic_extensions.rs"))
        .expect("写入 bionic 扩展 FFI 生成件");
}

fn collect_sources(directory: &std::path::Path, paths: &mut Vec<PathBuf>) {
    // 目录本身也登记,新增或删除文件同样触发重新计算。
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in std::fs::read_dir(directory).expect("编译器源码") {
        let path = entry.expect("源码路径").path();
        if path.is_dir() {
            collect_sources(&path, paths);
        } else {
            paths.push(path);
        }
    }
}
