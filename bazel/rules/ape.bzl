"""Rule that builds a C/C++ target for both Cosmopolitan x86_64 and aarch64 and fuses a Fat APE."""

def _ape_split_transition_impl(settings, attr):
    # Preserve --stamp so release builds embed DEVTOOLS_REVISION; normalize mode and Rust flags
    # so parent android_debug / host builds share the exact same Fat APE cache entry.
    return {
        "x64": {
            "//command_line_option:platforms": "//bazel/platforms:cosmo_x64",
            "//command_line_option:compilation_mode": "opt",
            "@rules_rust//rust/settings:extra_rustc_flags": [],
        },
        "arm64": {
            "//command_line_option:platforms": "//bazel/platforms:cosmo_arm64",
            "//command_line_option:compilation_mode": "opt",
            "@rules_rust//rust/settings:extra_rustc_flags": [],
        },
    }

_ape_split_transition = transition(
    implementation = _ape_split_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _ape_fat_binary_impl(ctx):
    x64_files = ctx.split_attr.src["x64"].files.to_list()
    arm64_files = ctx.split_attr.src["arm64"].files.to_list()
    if len(x64_files) != 1 or len(arm64_files) != 1:
        fail("ape_fat_binary src must produce 1 ELF per arch")
    x64_elf = x64_files[0]
    arm64_elf = arm64_files[0]

    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name)
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    ctx.actions.run(
        executable = py_exe,
        arguments = [
            ctx.file._script.path,
            ctx.file._apelink.path,
            ctx.file._pecheck.path,
            ctx.file._loader_x64.path,
            ctx.file._loader_a64.path,
            ctx.file._loader_m1.path,
            x64_elf.path,
            arm64_elf.path,
            out.path,
        ],
        inputs = depset(direct = [
            ctx.file._script,
            ctx.file._apelink,
            ctx.file._pecheck,
            ctx.file._loader_x64,
            ctx.file._loader_a64,
            ctx.file._loader_m1,
            x64_elf,
            arm64_elf,
        ]),
        outputs = [out],
        mnemonic = "ApeLink",
        progress_message = "Linking Fat APE %s" % ctx.label,
    )
    return [DefaultInfo(
        files = depset([out]),
        executable = out,
    )]

ape_fat_binary = rule(
    implementation = _ape_fat_binary_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            cfg = _ape_split_transition,
        ),
        "out": attr.string(default = ""),
        "_script": attr.label(
            default = Label("//bazel/rules:link_ape.py"),
            allow_single_file = True,
        ),
        "_apelink": attr.label(
            default = Label("@cosmocc//:bin/apelink"),
            allow_single_file = True,
        ),
        "_pecheck": attr.label(
            default = Label("@cosmocc//:bin/pecheck"),
            allow_single_file = True,
        ),
        "_loader_x64": attr.label(
            default = Label("@cosmocc//:bin/ape-x86_64.elf"),
            allow_single_file = True,
        ),
        "_loader_a64": attr.label(
            default = Label("@cosmocc//:bin/ape-aarch64.elf"),
            allow_single_file = True,
        ),
        "_loader_m1": attr.label(
            default = Label("@cosmocc//:bin/ape-m1.c"),
            allow_single_file = True,
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    executable = True,
    toolchains = ["@rules_python//python:toolchain_type"],
)
