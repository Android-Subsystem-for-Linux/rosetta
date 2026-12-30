"""Upstream unmodified Linux ARM64 Box64 native reference binary targets (ARM64 Dynarec)."""

load("@rules_cc//cc:defs.bzl", "cc_binary", "cc_library")
load("//bazel/rules:transitions.bzl", "linux_guest_opt_artifact")

_INTERPRETER_SRCS = [
    "src/emu/x64run.c",
    "src/emu/x64run0f.c",
    "src/emu/x64run66.c",
    "src/emu/x64run660f.c",
    "src/emu/x64run66f20f.c",
    "src/emu/x64run66f30f.c",
    "src/emu/x64run66d9.c",
    "src/emu/x64run66dd.c",
    "src/emu/x64run66f0.c",
    "src/emu/x64rund8.c",
    "src/emu/x64rund9.c",
    "src/emu/x64runda.c",
    "src/emu/x64rundb.c",
    "src/emu/x64rundc.c",
    "src/emu/x64rundd.c",
    "src/emu/x64runde.c",
    "src/emu/x64rundf.c",
    "src/emu/x64runf0.c",
    "src/emu/x64runf20f.c",
    "src/emu/x64runf30f.c",
    "src/emu/x64runavx.c",
    "src/emu/x64runavx0f.c",
    "src/emu/x64runavx0f38.c",
    "src/emu/x64runavx660f.c",
    "src/emu/x64runavxf20f.c",
    "src/emu/x64runavxf30f.c",
    "src/emu/x64runavx660f38.c",
    "src/emu/x64runavx660f3a.c",
    "src/emu/x64runavxf20f38.c",
    "src/emu/x64runavxf30f38.c",
    "src/emu/x64runavxf20f3a.c",
    "src/emu/x64runavxf30f3a.c",
]

_ARM64_DYNAREC_SRCS = [
    "src/dynarec/dynablock.c",
    "src/dynarec/dynarec_native.c",
    "src/dynarec/dynarec_native_functions.c",
    "src/dynarec/dynacache_reloc.c",
    "src/dynarec/dynacache_compress.c",
    "src/emu/x64test.c",
    "src/dynarec/arm64/dynarec_arm64_functions.c",
    "src/dynarec/arm64/dynarec_arm64_arch.c",
    "src/dynarec/arm64/arm64_immenc.c",
    "src/dynarec/arm64/arm64_printer.c",
    "src/dynarec/arm64/dynarec_arm64_jmpnext.c",
    "src/dynarec/arm64/dynarec_arm64_consts.c",
    "src/dynarec/arm64/updateflags_arm64.c",
]

_ARM64_DYNAREC_ASM_SRCS = [
    "src/dynarec/arm64/arm64_prolog.S",
    "src/dynarec/arm64/arm64_epilog.S",
    "src/dynarec/arm64/arm64_next.S",
    "src/dynarec/arm64/arm64_lock.S",
]

_ARM64_DYNAREC_PASS_SRCS = [
    "src/dynarec/dynarec_native_pass.c",
    "src/dynarec/arm64/dynarec_arm64_helper.c",
    "src/dynarec/arm64/dynarec_arm64_emit_tests.c",
    "src/dynarec/arm64/dynarec_arm64_emit_math.c",
    "src/dynarec/arm64/dynarec_arm64_emit_logic.c",
    "src/dynarec/arm64/dynarec_arm64_emit_shift.c",
    "src/dynarec/arm64/dynarec_arm64_00.c",
    "src/dynarec/arm64/dynarec_arm64_0f.c",
    "src/dynarec/arm64/dynarec_arm64_66.c",
    "src/dynarec/arm64/dynarec_arm64_d8.c",
    "src/dynarec/arm64/dynarec_arm64_d9.c",
    "src/dynarec/arm64/dynarec_arm64_da.c",
    "src/dynarec/arm64/dynarec_arm64_db.c",
    "src/dynarec/arm64/dynarec_arm64_dc.c",
    "src/dynarec/arm64/dynarec_arm64_dd.c",
    "src/dynarec/arm64/dynarec_arm64_de.c",
    "src/dynarec/arm64/dynarec_arm64_df.c",
    "src/dynarec/arm64/dynarec_arm64_f0.c",
    "src/dynarec/arm64/dynarec_arm64_660f.c",
    "src/dynarec/arm64/dynarec_arm64_66f20f.c",
    "src/dynarec/arm64/dynarec_arm64_66f30f.c",
    "src/dynarec/arm64/dynarec_arm64_66f0.c",
    "src/dynarec/arm64/dynarec_arm64_f20f.c",
    "src/dynarec/arm64/dynarec_arm64_f30f.c",
    "src/dynarec/arm64/dynarec_arm64_avx.c",
    "src/dynarec/arm64/dynarec_arm64_avx_0f.c",
    "src/dynarec/arm64/dynarec_arm64_avx_0f38.c",
    "src/dynarec/arm64/dynarec_arm64_avx_66_0f.c",
    "src/dynarec/arm64/dynarec_arm64_avx_f2_0f.c",
    "src/dynarec/arm64/dynarec_arm64_avx_f3_0f.c",
    "src/dynarec/arm64/dynarec_arm64_avx_66_0f38.c",
    "src/dynarec/arm64/dynarec_arm64_avx_66_0f3a.c",
    "src/dynarec/arm64/dynarec_arm64_avx_f2_0f38.c",
    "src/dynarec/arm64/dynarec_arm64_avx_f2_0f3a.c",
    "src/dynarec/arm64/dynarec_arm64_avx_f3_0f38.c",
    "src/dynarec/arm64/updateflags_arm64_pass.c",
]

def box64_native_targets(mainobj_core_srcs, wrapped_srcs, wrapped32_srcs, base_copts):
    """Defines upstream unmodified Linux ARM64 Box64 Dynarec targets inside @box64_src."""
    native_copts = base_copts + [
        "-DDYNAREC",
        "-DARM64",
        "-w",
    ]

    cc_library(
        name = "box64_native_headers",
        features = ["-external_include_paths"],
        includes = ["src/dynarec/arm64"],
        tags = ["manual"],
        deps = [":box64_headers"],
    )

    cc_library(
        name = "box64_native_mainobj",
        srcs = mainobj_core_srcs + [
            "src/core.c",
            "src/dynarec/dynarec.c",
            "src/libtools/signals.c",
            "src/libtools/signal32.c",
            "src/os/sysinfo.c",
            "src/tools/bridge.c",
            ":box64_wrapper_c",
            ":box64_wrapper32_c",
        ] + wrapped_srcs + wrapped32_srcs,
        copts = native_copts,
        features = ["-external_include_paths"],
        tags = ["manual"],
        deps = [":box64_native_headers"],
        alwayslink = True,
    )

    cc_library(
        name = "box64_native_interpreter",
        srcs = _INTERPRETER_SRCS,
        copts = native_copts,
        features = ["-external_include_paths"],
        tags = ["manual"],
        deps = [":box64_native_headers"],
    )

    cc_library(
        name = "box64_native_test_interpreter",
        srcs = _INTERPRETER_SRCS,
        copts = native_copts + ["-DTEST_INTERPRETER"],
        features = ["-external_include_paths"],
        tags = ["manual"],
        deps = [":box64_native_headers"],
    )

    cc_library(
        name = "box64_native_dynarec_core",
        srcs = _ARM64_DYNAREC_SRCS,
        copts = native_copts,
        features = ["-external_include_paths"],
        tags = ["manual"],
        deps = [":box64_native_headers"],
    )

    cc_library(
        name = "box64_native_dynarec_asm",
        srcs = _ARM64_DYNAREC_ASM_SRCS,
        copts = native_copts + ["-mcpu=cortex-a76"],
        features = ["-external_include_paths"],
        tags = ["manual"],
        deps = [":box64_native_headers"],
    )

    for step in range(4):
        cc_library(
            name = "box64_native_dynarec_pass%d" % step,
            srcs = _ARM64_DYNAREC_PASS_SRCS,
            copts = native_copts + ["-DSTEP=%d" % step],
            features = ["-external_include_paths"],
            tags = ["manual"],
            deps = [":box64_native_headers"],
        )

    cc_binary(
        name = "box64_native_raw",
        linkopts = [
            "-no-pie",
            "-Wl,--export-dynamic",
            "-rdynamic",
            "-Wl,--image-base=0x34800000",
            "-Wl,--no-as-needed",
            "-lc",
            "-lm",
            "-ldl",
            "-lrt",
            "-lpthread",
            "-lresolv",
            "-lutil",
            "-Wl,--as-needed",
            "-lgcc_s",
        ],
        tags = ["manual"],
        deps = [
            ":box64_native_dynarec_asm",
            ":box64_native_dynarec_core",
            ":box64_native_dynarec_pass0",
            ":box64_native_dynarec_pass1",
            ":box64_native_dynarec_pass2",
            ":box64_native_dynarec_pass3",
            ":box64_native_interpreter",
            ":box64_native_mainobj",
            ":box64_native_test_interpreter",
        ],
    )

    linux_guest_opt_artifact(
        name = "box64_native",
        src = ":box64_native_raw",
        out = "box64",
    )
