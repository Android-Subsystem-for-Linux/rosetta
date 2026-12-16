"""Unified Bazel cc_toolchain_config reusing Android NDK's bundled LLVM/Clang/LLD.

Serves all Android and Linux cross-compilation targets with zero standalone LLVM download:
- `android_arm64_api29` (aarch64-linux-android29, prioritizes api-29 libc.so over static libc.a)
- `linux_arm64_gnu`     (aarch64-unknown-linux-gnu + Debian glibc 2.37 + libc++ 18 headers)
- `linux_arm64_musl`    (aarch64-unknown-linux-musl + Debian musl-dev + libgcc-13-dev, static)
- `linux_x86_64_gnu`    (x86_64-unknown-linux-gnu + Debian glibc 2.44)
"""

load("@rules_cc//cc:action_names.bzl", "ACTION_NAMES")
load(
    "@rules_cc//cc:cc_toolchain_config_lib.bzl",
    "feature",
    "flag_group",
    "flag_set",
    "tool_path",
)
load("@rules_cc//cc:defs.bzl", "CcToolchainConfigInfo")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")

ALL_C_COMPILE_ACTIONS = [
    ACTION_NAMES.c_compile,
    ACTION_NAMES.assemble,
    ACTION_NAMES.preprocess_assemble,
]

ALL_CPP_COMPILE_ACTIONS = [
    ACTION_NAMES.cpp_compile,
    ACTION_NAMES.cpp_header_parsing,
    ACTION_NAMES.cpp_module_compile,
]

ALL_COMPILE_ACTIONS = ALL_C_COMPILE_ACTIONS + ALL_CPP_COMPILE_ACTIONS

ALL_LINK_ACTIONS = [
    ACTION_NAMES.cpp_link_executable,
    ACTION_NAMES.cpp_link_dynamic_library,
    ACTION_NAMES.cpp_link_nodeps_dynamic_library,
]

def _ndk_llvm_cc_toolchain_config_impl(ctx):
    mode = ctx.attr.mode
    exe = ".exe" if ctx.attr.is_windows else ""
    ndk_root = ctx.label.workspace_root + "/prebuilt"
    ndk_abs = ctx.attr.ndk_prebuilt_abs

    # Use clang as the driver across all 4 targets so C files compile without
    # C++-mode warnings and non-C++ guest binaries never implicitly link libc++.
    tool_paths = [
        tool_path(name = "gcc", path = "prebuilt/bin/clang" + exe),
        tool_path(name = "cpp", path = "prebuilt/bin/clang++" + exe),
        tool_path(name = "ld", path = "prebuilt/bin/ld.lld" + exe),
        tool_path(name = "ar", path = "prebuilt/bin/llvm-ar" + exe),
        tool_path(name = "nm", path = "prebuilt/bin/llvm-nm" + exe),
        tool_path(name = "objcopy", path = "prebuilt/bin/llvm-objcopy" + exe),
        tool_path(name = "objdump", path = "prebuilt/bin/llvm-objdump" + exe),
        tool_path(name = "strip", path = "prebuilt/bin/llvm-strip" + exe),
    ]

    compile_flags = ["-no-canonical-prefixes"]
    cxx_flags = []
    link_flags = ["-no-canonical-prefixes", "-fuse-ld=lld"]
    builtin_dirs = [ndk_root + "/lib/clang"]
    if ndk_abs:
        builtin_dirs.append(ndk_abs + "/lib/clang")

    supports_pic_enabled = True

    if mode == "android_arm64_api29":
        target_triple = "aarch64-linux-android29"
        sysroot_rel = ndk_root + "/sysroot"
        sysroot_abs = ndk_abs + "/sysroot" if ndk_abs else ""
        compile_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-fPIC",
        ])
        link_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            # Prioritize API 29 dynamic libc.so ahead of parent dir static libc.a
            # (NDK r30 libc.a defines rust_eh_personality and collides with Rust libstd).
            "-L" + sysroot_rel + "/usr/lib/aarch64-linux-android/29",
            # Link shared libc++_shared.so only when C++ symbols are actually referenced,
            # so pure C/Rust libraries do not acquire an unused libc++_shared.so dependency.
            "-Wl,--as-needed",
            "-lc++_shared",
            "-Wl,--no-as-needed",
            "-lm",
            "-Wl,-z,max-page-size=16384",
            "-Wl,-z,noexecstack",
            "-Wl,-z,relro",
            "-Wl,-z,now",
            "-Wl,--build-id=sha1",
        ])
        builtin_dirs.extend([
            sysroot_rel + "/usr/include",
            sysroot_rel + "/usr/include/c++/v1",
            sysroot_rel + "/usr/include/aarch64-linux-android",
        ])
        if sysroot_abs:
            builtin_dirs.extend([
                sysroot_abs + "/usr/include",
                sysroot_abs + "/usr/include/c++/v1",
                sysroot_abs + "/usr/include/aarch64-linux-android",
            ])
        target_cpu = "arm64-v8a"
        target_libc = "bionic"

    elif mode == "linux_arm64_gnu":
        target_triple = "aarch64-unknown-linux-gnu"
        sysroot_rel = ctx.attr.sysroot.label.workspace_root + "/sysroot"
        compile_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-isystem",
            sysroot_rel + "/usr/include/aarch64-linux-gnu",
            "-isystem",
            sysroot_rel + "/usr/include",
        ])
        cxx_flags.extend([
            "-nostdinc++",
            "-isystem",
            sysroot_rel + "/usr/lib/llvm-18/include/c++/v1",
        ])
        link_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-B" + sysroot_rel + "/usr/lib/aarch64-linux-gnu",
            "-B" + sysroot_rel + "/usr/lib/gcc/aarch64-linux-gnu/13",
            "-L" + sysroot_rel + "/usr/lib/aarch64-linux-gnu",
            "-L" + sysroot_rel + "/usr/lib/gcc/aarch64-linux-gnu/13",
            "-L" + sysroot_rel + "/usr/lib/llvm-18/lib",
            "-Wl,-rpath-link," + sysroot_rel + "/usr/lib/llvm-18/lib",
            "-Wl,-rpath-link," + sysroot_rel + "/usr/lib/aarch64-linux-gnu",
            "-rtlib=libgcc",
        ])
        builtin_dirs.extend([
            sysroot_rel + "/usr/include",
            sysroot_rel + "/usr/include/aarch64-linux-gnu",
            sysroot_rel + "/usr/lib/llvm-18/include/c++/v1",
        ])
        target_cpu = "aarch64"
        target_libc = "gnu"

    elif mode == "linux_arm64_musl":
        target_triple = "aarch64-unknown-linux-musl"
        sysroot_rel = ctx.attr.sysroot.label.workspace_root + "/sysroot"
        supports_pic_enabled = False
        compile_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-isystem",
            sysroot_rel + "/usr/include/aarch64-linux-musl",
            "-isystem",
            sysroot_rel + "/usr/include",
        ])
        link_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-static",
            "-rtlib=libgcc",
            "-B" + sysroot_rel + "/usr/lib/aarch64-linux-musl",
            "-B" + sysroot_rel + "/usr/lib/gcc/aarch64-linux-gnu/13",
            "-L" + sysroot_rel + "/usr/lib/aarch64-linux-musl",
            "-L" + sysroot_rel + "/usr/lib/gcc/aarch64-linux-gnu/13",
            "-Wl,--build-id=none",
        ])
        builtin_dirs.extend([
            sysroot_rel + "/usr/include/aarch64-linux-musl",
            sysroot_rel + "/usr/include",
        ])
        target_cpu = "aarch64"
        target_libc = "musl"

    elif mode == "linux_x86_64_gnu":
        target_triple = "x86_64-unknown-linux-gnu"
        sysroot_rel = ctx.attr.sysroot.label.workspace_root + "/sysroot"
        compile_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-isystem",
            sysroot_rel + "/usr/include/x86_64-linux-gnu",
            "-isystem",
            sysroot_rel + "/usr/include",
        ])
        cxx_flags.extend([
            "-nostdinc++",
            "-isystem",
            sysroot_rel + "/usr/lib/llvm-18/include/c++/v1",
        ])
        link_flags.extend([
            "--target=" + target_triple,
            "--sysroot=" + sysroot_rel,
            "-B" + sysroot_rel + "/usr/lib/x86_64-linux-gnu",
            "-B" + sysroot_rel + "/usr/lib/gcc/x86_64-linux-gnu/16",
            "-L" + sysroot_rel + "/usr/lib/x86_64-linux-gnu",
            "-L" + sysroot_rel + "/usr/lib/gcc/x86_64-linux-gnu/16",
            "-L" + sysroot_rel + "/usr/lib/llvm-18/lib",
            "-Wl,-rpath-link," + sysroot_rel + "/usr/lib/llvm-18/lib",
            "-Wl,-rpath-link," + sysroot_rel + "/usr/lib/x86_64-linux-gnu",
            "-rtlib=libgcc",
        ])
        builtin_dirs.extend([
            sysroot_rel + "/usr/include",
            sysroot_rel + "/usr/include/x86_64-linux-gnu",
            sysroot_rel + "/usr/lib/llvm-18/include/c++/v1",
        ])
        target_cpu = "k8"
        target_libc = "gnu"
    else:
        fail("unsupported NDK LLVM toolchain mode: " + mode)

    compile_flag_sets = []
    if cxx_flags:
        # C++ standard library headers must precede C sysroot headers so libc++ wrappers
        # (<stdint.h>, <math.h>, etc.) intercept before glibc headers.
        compile_flag_sets.append(
            flag_set(
                actions = ALL_CPP_COMPILE_ACTIONS,
                flag_groups = [flag_group(flags = cxx_flags)],
            ),
        )
    compile_flag_sets.append(
        flag_set(
            actions = ALL_COMPILE_ACTIONS,
            flag_groups = [flag_group(flags = compile_flags)],
        ),
    )

    features = [
        feature(
            name = "default_compile_flags",
            enabled = True,
            flag_sets = compile_flag_sets,
        ),
        feature(
            name = "default_link_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = ALL_LINK_ACTIONS,
                    flag_groups = [flag_group(flags = link_flags)],
                ),
            ],
        ),
        feature(
            name = "supports_pic",
            enabled = supports_pic_enabled,
        ),
        feature(
            name = "supports_dynamic_linker",
            enabled = supports_pic_enabled,
        ),
        feature(
            name = "dbg",
            flag_sets = [
                flag_set(
                    actions = ALL_COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = ["-g"])],
                ),
            ],
        ),
        feature(
            name = "opt",
            flag_sets = [
                flag_set(
                    actions = ALL_COMPILE_ACTIONS,
                    flag_groups = [flag_group(flags = ["-O2", "-DNDEBUG"])],
                ),
            ],
        ),
        feature(name = "fastbuild"),
        feature(
            name = "user_compile_flags",
            enabled = True,
            flag_sets = [
                flag_set(
                    actions = ALL_COMPILE_ACTIONS,
                    flag_groups = [
                        flag_group(
                            flags = ["%{user_compile_flags}"],
                            iterate_over = "user_compile_flags",
                            expand_if_available = "user_compile_flags",
                        ),
                    ],
                ),
            ],
        ),
    ]

    return cc_common.create_cc_toolchain_config_info(
        ctx = ctx,
        features = features,
        cxx_builtin_include_directories = builtin_dirs,
        toolchain_identifier = "ndk-llvm-" + mode,
        host_system_name = "local",
        target_system_name = target_triple,
        target_cpu = target_cpu,
        target_libc = target_libc,
        compiler = "clang",
        abi_version = target_libc,
        abi_libc_version = target_libc,
        tool_paths = tool_paths,
    )

ndk_llvm_cc_toolchain_config = rule(
    implementation = _ndk_llvm_cc_toolchain_config_impl,
    attrs = {
        "mode": attr.string(
            mandatory = True,
            values = [
                "android_arm64_api29",
                "linux_arm64_gnu",
                "linux_arm64_musl",
                "linux_x86_64_gnu",
            ],
        ),
        "sysroot": attr.label(),
        "is_windows": attr.bool(default = False),
        "ndk_prebuilt_abs": attr.string(default = ""),
    },
    provides = [CcToolchainConfigInfo],
)
