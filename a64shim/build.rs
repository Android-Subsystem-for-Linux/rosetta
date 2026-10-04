use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let sysmsg_header = root.join("abi/gvisor/sysmsg_abi.h");
    let sysmsg_include = root.join("abi/gvisor");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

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
            .output().expect("查找 macOS SDK");
        assert!(sdk.status.success(), "查找 macOS SDK 失败");
        let sdk = String::from_utf8(sdk.stdout).expect("SDK 路径为 UTF-8");
        bindgen::Builder::default()
            .header_contents("rosetta_apple_cache.h", "#include <libkern/OSCacheControl.h>\n")
            .clang_args(["-isysroot", sdk.trim()])
            .allowlist_function("sys_icache_invalidate")
            .allowlist_function("sys_dcache_flush")
            .generate().expect("从 Apple SDK 生成缓存维护 FFI")
            .write_to_file(out.join("ffi_apple_cache.rs")).expect("写入 Apple 缓存 FFI");
    }
    // 宿主只编译纯译码/缓存模块,不把 Android 信号 ABI 带入宿主。
    if !target_android {
        return;
    }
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

    bindgen::Builder::default()
        .header_contents(
            "rosetta_ndk_signals.h",
            "#include <signal.h>\n#include <pthread.h>\n#include <ucontext.h>\n#include <asm/sigcontext.h>\n#include <asm-generic/mman-common.h>\n#include <sys/system_properties.h>\ntypedef int (*a64_sigaction_fn)(int, const struct sigaction *, struct sigaction *);\ntypedef int (*a64_probe_go_fn)(void);\n",
        )
        .clang_args(clang_args.clone())
        .allowlist_type("ucontext_t")
        .allowlist_type("mcontext_t")
        .allowlist_type("sigaction")
        .allowlist_type("a64_sigaction_fn")
        .allowlist_type("a64_probe_go_fn")
        .allowlist_type("stack_t")
        .allowlist_function("__system_property_get")
        .allowlist_var("PROP_VALUE_MAX")
        .allowlist_type("fpsimd_context")
        .allowlist_type("timespec")
        .allowlist_function("sigaction")
        .allowlist_function("sigaltstack")
        .allowlist_function("sigemptyset")
        .allowlist_function("sigaddset")
        .allowlist_function("sigismember")
        .allowlist_function("pthread_sigmask")
        .allowlist_function("sigtimedwait")
        .allowlist_var("FPSIMD_MAGIC")
        .allowlist_var("MAP_FIXED_NOREPLACE")
        .generate()
        .expect("从 NDK 头文件生成信号帧 FFI")
        .write_to_file(out.join("ffi_ndk_signals.rs"))
        .expect("写入 NDK 信号 FFI 生成件");

    bindgen::Builder::default()
        .header_contents(
            "rosetta_ndk_sockets.h",
            "#define _GNU_SOURCE 1\n#include <sys/socket.h>\n#include <sys/uio.h>\n",
        )
        .clang_args(clang_args.clone())
        .allowlist_type("msghdr")
        .allowlist_type("cmsghdr")
        .allowlist_type("iovec")
        .allowlist_type("ucred")
        .allowlist_function("getsockopt")
        .allowlist_function("process_vm_readv")
        .allowlist_var("SOL_SOCKET")
        .allowlist_var("SO_PEERCRED")
        .allowlist_var("SCM_RIGHTS")
        .allowlist_var("MSG_CMSG_CLOEXEC")
        .allowlist_var("MSG_CTRUNC")
        .generate()
        .expect("从 NDK socket 头文件生成 Rust FFI")
        .write_to_file(out.join("ffi_ndk_sockets.rs"))
        .expect("写入 NDK socket FFI 生成件");
}
