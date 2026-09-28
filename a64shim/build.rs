use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-env-changed=ROSETTA_GUM_DEVKIT");
    let gum = env::var_os("ROSETTA_GUM_DEVKIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            root.join("../third_party/frida-gum/build/rosetta-android-arm64/gum/devkit")
        });
    let header = gum.join("frida-gum.h");
    let sysmsg_header = root.join("abi/gvisor/sysmsg_abi.h");
    let sysmsg_include = root.join("abi/gvisor");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    println!("cargo:rerun-if-changed={}", header.display());
    println!(
        "cargo:rerun-if-changed={}",
        gum.join("libfrida-gum.a").display()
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
        println!("cargo:rustc-link-search=native={}", gum.display());
        println!("cargo:rustc-link-lib=static=frida-gum");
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

    bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_args(clang_args.clone())
        .allowlist_type("GumArm64CpuContext")
        .allowlist_type("GumCpuContext")
        .allowlist_type("GumStalker.*")
        .allowlist_type("GumExceptor.*")
        .allowlist_type("GumException.*")
        .allowlist_type("GumArm64VectorReg")
        .allowlist_type("GumArm64Writer")
        .allowlist_type("arm64_insn")
        .allowlist_type("cs_insn")
        .allowlist_function("gum_init_embedded")
        .allowlist_function("gum_stalker_is_supported")
        .allowlist_function("gum_stalker_new")
        .allowlist_function("gum_stalker_set_code_address_mapping")
        .allowlist_function("gum_stalker_set_code_address_fault_observer")
        .allowlist_function("gum_stalker_set_code_address_validator")
        .allowlist_function("gum_stalker_set_trust_threshold")
        .allowlist_function("gum_stalker_follow_me")
        .allowlist_function("gum_stalker_unfollow_me")
        .allowlist_function("gum_stalker_activate")
        .allowlist_function("gum_stalker_deactivate")
        .allowlist_function("gum_stalker_recompile")
        .allowlist_function("gum_stalker_invalidate_for_thread")
        .allowlist_function("gum_stalker_prefetch")
        .allowlist_function("gum_clear_cache")
        .allowlist_function("gum_stalker_transformer_make_from_callback")
        .allowlist_function("gum_stalker_iterator_next")
        .allowlist_function("gum_stalker_iterator_keep")
        .allowlist_function("gum_stalker_iterator_put_branch_to_address")
        .allowlist_function("gum_stalker_iterator_set_continuation")
        .allowlist_function("gum_stalker_iterator_put_callout")
        .allowlist_function("gum_exceptor_obtain")
        .allowlist_function("gum_exceptor_add")
        .allowlist_function("gum_arm64_writer_put_branch_address")
        .allowlist_function("gum_arm64_writer_put_ldr_reg_u64")
        .allowlist_function("gum_arm64_writer_put_ldr_reg_reg_offset")
        .allowlist_function("gum_arm64_writer_put_ldp_reg_reg_reg_offset")
        .allowlist_function("gum_arm64_writer_put_stp_reg_reg_reg_offset")
        .allowlist_function("gum_arm64_writer_put_str_reg_reg_offset")
        .allowlist_function("gum_arm64_writer_put_mov_nzcv_reg")
        .allowlist_function("gum_arm64_writer_put_mov_reg_nzcv")
        .allowlist_function("gum_arm64_writer_put_mov_reg_reg")
        .allowlist_function("gum_arm64_writer_put_cmp_reg_reg")
        .allowlist_function("gum_arm64_writer_put_and_reg_reg_imm")
        .allowlist_function("gum_arm64_writer_put_uxtw_reg_reg")
        .allowlist_function("gum_arm64_writer_put_lsl_reg_imm")
        .allowlist_function("gum_arm64_writer_put_b_cond_label")
        .allowlist_function("gum_arm64_writer_put_brk_imm")
        .allowlist_function("gum_arm64_writer_put_b_label")
        .allowlist_function("gum_arm64_writer_put_push_reg_reg")
        .allowlist_function("gum_arm64_writer_put_pop_reg_reg")
        .allowlist_function("gum_arm64_writer_put_cbz_reg_label")
        .allowlist_function("gum_arm64_writer_put_label")
        .allowlist_function("gum_arm64_writer_put_add_reg_reg_imm")
        .allowlist_function("gum_arm64_writer_put_add_reg_reg_reg")
        .allowlist_function("gum_arm64_writer_put_sub_reg_reg_imm")
        .allowlist_function("gum_arm64_writer_put_sub_reg_reg_reg")
        .allowlist_function("gum_arm64_writer_put_br_reg_no_auth")
        .allowlist_function("gum_arm64_writer_put_instruction")
        .allowlist_function("gum_arm64_writer_new")
        .allowlist_function("gum_arm64_writer_offset")
        .allowlist_function("gum_arm64_writer_flush")
        .allowlist_function("gum_arm64_writer_unref")
        .allowlist_var("ARM64_REG_X0")
        .allowlist_var("ARM64_REG_X19")
        .allowlist_var("ARM64_REG_X16")
        .allowlist_var("ARM64_REG_X17")
        .allowlist_var("ARM64_REG_X18")
        .allowlist_var("ARM64_REG_SP")
        .allowlist_var("ARM64_REG_FP")
        .allowlist_var("ARM64_REG_LR")
        .allowlist_function("_frida_g_object_unref")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("从固定版本的 Gum 头文件生成 Rust FFI")
        .write_to_file(out.join("ffi_gum.rs"))
        .expect("写入 Gum FFI 生成件");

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
            "#include <signal.h>\n#include <ucontext.h>\n#include <asm/sigcontext.h>\n#include <asm-generic/mman-common.h>\n",
        )
        .clang_args(clang_args.clone())
        .allowlist_type("ucontext_t")
        .allowlist_type("mcontext_t")
        .allowlist_type("sigaction")
        .allowlist_type("stack_t")
        .allowlist_type("fpsimd_context")
        .allowlist_type("timespec")
        .allowlist_function("sigaction")
        .allowlist_function("sigaltstack")
        .allowlist_var("FPSIMD_MAGIC")
        .allowlist_var("MAP_FIXED_NOREPLACE")
        .generate()
        .expect("从 NDK 头文件生成信号帧 FFI")
        .write_to_file(out.join("ffi_ndk_signals.rs"))
        .expect("写入 NDK 信号 FFI 生成件");

    bindgen::Builder::default()
        .header_contents(
            "rosetta_ndk_sockets.h",
            "#include <sys/socket.h>\n#include <sys/uio.h>\n",
        )
        .clang_args(clang_args.clone())
        .allowlist_type("msghdr")
        .allowlist_type("cmsghdr")
        .allowlist_type("iovec")
        .allowlist_type("ucred")
        .allowlist_function("getsockopt")
        .allowlist_var("SOL_SOCKET")
        .allowlist_var("SO_PEERCRED")
        .allowlist_var("SCM_RIGHTS")
        .allowlist_var("MSG_CMSG_CLOEXEC")
        .allowlist_var("MSG_CTRUNC")
        .generate()
        .expect("从 NDK socket 头文件生成 Rust FFI")
        .write_to_file(out.join("ffi_ndk_sockets.rs"))
        .expect("写入 NDK socket FFI 生成件");

    if env::var_os("CARGO_FEATURE_DIRECT_PROBES").is_some()
        || env::var_os("CARGO_FEATURE_WINDOW_PROBES").is_some()
    {
        bindgen::Builder::default()
            .header_contents("rosetta_ndk_log.h", "#include <android/log.h>\n")
            .clang_args(clang_args)
            .allowlist_function("__android_log_write")
            .allowlist_type("android_LogPriority")
            .allowlist_var("ANDROID_LOG_INFO")
            .generate()
            .expect("从 NDK 头文件生成设备探针日志 FFI")
            .write_to_file(out.join("ffi_ndk_log.rs"))
            .expect("写入 NDK 日志 FFI 生成件");
    }
}
