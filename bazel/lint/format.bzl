"""Workspace-wide formatter runnable (`bazel run //bazel/lint:format`) and format/lint test rules."""

def _to_rf(sp):
    if sp.startswith("../"):
        return sp[3:]
    return "_main/" + sp

def _workspace_formatter_impl(ctx):
    go_sdk = ctx.toolchains["@io_bazel_rules_go//go:toolchain"].sdk
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    buildifier_bin = ctx.toolchains["//bazel/toolchains/buildifier:toolchain_type"].binary
    ruff_bin = ctx.toolchains["//bazel/toolchains/ruff:toolchain_type"].binary
    rustfmt_rloc = ctx.executable._rustfmt.short_path
    clang_fmt_rloc = ctx.file._clang_format.short_path
    ktlint_rloc = ctx.executable._ktlint.short_path
    script_rloc = ctx.file._script.short_path

    go_rf = _to_rf(go_sdk.go.short_path)
    gofmt_rf = go_rf.rsplit("/", 1)[0] + "/gofmt" + (".exe" if go_sdk.go.basename.endswith(".exe") else "")

    wrapper = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = """#!/usr/bin/env bash
set -euo pipefail
RUNFILES_DIR="${{BASH_SOURCE[0]}}.runfiles"
if [ ! -d "$RUNFILES_DIR" ]; then
    RUNFILES_DIR="${{RUNFILES_DIR:-$PWD}}"
fi
exec "{py_exe}" "$RUNFILES_DIR/{script}" \\
    --rustfmt "$RUNFILES_DIR/{rustfmt}" \\
    --gofmt "$RUNFILES_DIR/{gofmt}" \\
    --clang-format "$RUNFILES_DIR/{clang_fmt}" \\
    --ktlint "$RUNFILES_DIR/{ktlint}" \\
    --buildifier "$RUNFILES_DIR/{buildifier}" \\
    --ruff "$RUNFILES_DIR/{ruff}" \\
    "$@"
""".format(
            py_exe = py_exe,
            script = _to_rf(script_rloc),
            rustfmt = _to_rf(rustfmt_rloc),
            gofmt = gofmt_rf,
            clang_fmt = _to_rf(clang_fmt_rloc),
            ktlint = _to_rf(ktlint_rloc),
            buildifier = _to_rf(buildifier_bin.short_path),
            ruff = _to_rf(ruff_bin.short_path),
        ),
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file._clang_format,
            buildifier_bin,
            ruff_bin,
            go_sdk.go,
        ] + go_sdk.tools.to_list() + ctx.files._llvm_runtime_libs,
    ).merge(ctx.attr._rustfmt[DefaultInfo].default_runfiles).merge(
        ctx.attr._ktlint[DefaultInfo].default_runfiles,
    )

    return [DefaultInfo(
        executable = wrapper,
        runfiles = runfiles,
    )]

workspace_formatter = rule(
    implementation = _workspace_formatter_impl,
    attrs = {
        "_script": attr.label(default = Label("//bazel/lint:format.py"), allow_single_file = True),
        "_rustfmt": attr.label(
            default = Label("@rules_rust//tools/upstream_wrapper:rustfmt"),
            executable = True,
            cfg = "exec",
        ),
        "_clang_format": attr.label(
            default = Label("@ndk_tools//:clang_format"),
            allow_single_file = True,
        ),
        "_ktlint": attr.label(
            default = Label("//tools/lint-bridge:ktlint_cli"),
            executable = True,
            cfg = "exec",
        ),
        "_llvm_runtime_libs": attr.label(
            default = Label("@ndk_tools//:llvm_runtime_libs"),
        ),
    },
    executable = True,
    toolchains = [
        "//bazel/toolchains/buildifier:toolchain_type",
        "//bazel/toolchains/ruff:toolchain_type",
        "@io_bazel_rules_go//go:toolchain",
        "@rules_python//python:toolchain_type",
    ],
)

def _clang_format_test_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    src_files = ctx.files.srcs
    args_list = " ".join(['"$RUNFILES_DIR/{}"'.format(_to_rf(f.short_path)) for f in src_files])
    wrapper = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = """#!/usr/bin/env bash
set -euo pipefail
RUNFILES_DIR="${{TEST_SRCDIR:-${{BASH_SOURCE[0]}}.runfiles}}"
exec "{py_exe}" "$RUNFILES_DIR/{script}" \\
    --check-clang-format \\
    --clang-format "$RUNFILES_DIR/{clang_fmt}" \\
    -- {args_list}
""".format(
            py_exe = py_exe,
            script = _to_rf(ctx.file._script.short_path),
            clang_fmt = _to_rf(ndk.clang_format.short_path),
            args_list = args_list,
        ),
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file._style,
            ndk.clang_format,
        ] + src_files,
        transitive_files = ndk.llvm_runtime_libs,
    )
    return [DefaultInfo(
        executable = wrapper,
        runfiles = runfiles,
    )]

clang_format_test = rule(
    implementation = _clang_format_test_impl,
    test = True,
    attrs = {
        "srcs": attr.label_list(
            mandatory = True,
            allow_files = [".c", ".cc", ".cpp", ".h", ".hpp"],
        ),
        "_script": attr.label(
            default = Label("//bazel/lint:format.py"),
            allow_single_file = True,
        ),
        "_style": attr.label(
            default = Label("//:.clang-format"),
            allow_single_file = True,
        ),
    },
    toolchains = [
        "//bazel/toolchains/ndk:tools_toolchain_type",
        "@rules_python//python:toolchain_type",
    ],
)

def _buildifier_test_impl(ctx):
    buildifier_bin = ctx.toolchains["//bazel/toolchains/buildifier:toolchain_type"].binary
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    manifest = ctx.file.manifest
    warnings_arg = ""
    if ctx.attr.warnings:
        warnings_arg = '    --buildifier-warnings="{}" \\\n'.format(ctx.attr.warnings)

    wrapper = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = """#!/usr/bin/env bash
set -euo pipefail
RUNFILES_DIR="${{TEST_SRCDIR:-${{BASH_SOURCE[0]}}.runfiles}}"
exec "{py_exe}" "$RUNFILES_DIR/{script}" \\
    --check-buildifier \\
    --buildifier "$RUNFILES_DIR/{buildifier}" \\
    --manifest "$RUNFILES_DIR/{manifest}" \\
{warnings_arg}    --repo-dir "$(dirname "$RUNFILES_DIR/{manifest}")"
""".format(
            py_exe = py_exe,
            script = _to_rf(ctx.file._script.short_path),
            buildifier = _to_rf(buildifier_bin.short_path),
            manifest = _to_rf(manifest.short_path),
            warnings_arg = warnings_arg,
        ),
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            buildifier_bin,
            manifest,
        ] + ctx.files.srcs,
    )
    return [DefaultInfo(
        executable = wrapper,
        runfiles = runfiles,
    )]

buildifier_test = rule(
    implementation = _buildifier_test_impl,
    test = True,
    attrs = {
        "srcs": attr.label_list(
            mandatory = True,
            allow_files = True,
        ),
        "manifest": attr.label(
            mandatory = True,
            allow_single_file = [".json"],
        ),
        "warnings": attr.string(default = ""),
        "_script": attr.label(
            default = Label("//bazel/lint:format.py"),
            allow_single_file = True,
        ),
    },
    toolchains = [
        "//bazel/toolchains/buildifier:toolchain_type",
        "@rules_python//python:toolchain_type",
    ],
)

def _ruff_test_impl(ctx, *, check_flag):
    ruff_bin = ctx.toolchains["//bazel/toolchains/ruff:toolchain_type"].binary
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    src_files = [f for f in ctx.files.srcs if f.extension == "py"]
    files_manifest = ctx.actions.declare_file(ctx.label.name + ".files.txt")
    ctx.actions.write(
        output = files_manifest,
        content = "\n".join([_to_rf(f.short_path) for f in src_files]) + "\n",
    )

    wrapper = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = """#!/usr/bin/env bash
set -euo pipefail
RUNFILES_DIR="${{TEST_SRCDIR:-${{BASH_SOURCE[0]}}.runfiles}}"
export RUNFILES_DIR
exec "{py_exe}" "$RUNFILES_DIR/{script}" \\
    {check_flag} \\
    --ruff "$RUNFILES_DIR/{ruff}" \\
    --ruff-config "$RUNFILES_DIR/{config}" \\
    --files-list "$RUNFILES_DIR/{files_manifest}"
""".format(
            py_exe = py_exe,
            script = _to_rf(ctx.file._script.short_path),
            check_flag = check_flag,
            ruff = _to_rf(ruff_bin.short_path),
            config = _to_rf(ctx.file.config.short_path),
            files_manifest = _to_rf(files_manifest.short_path),
        ),
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file.config,
            ruff_bin,
            files_manifest,
        ] + src_files,
    )
    return [DefaultInfo(
        executable = wrapper,
        runfiles = runfiles,
    )]

def _ruff_check_test_impl(ctx):
    return _ruff_test_impl(ctx, check_flag = "--check-ruff")

def _ruff_format_test_impl(ctx):
    return _ruff_test_impl(ctx, check_flag = "--check-ruff-format")

_RUFF_TEST_ATTRS = {
    "srcs": attr.label_list(
        mandatory = True,
        allow_files = [".py"],
    ),
    "config": attr.label(
        default = Label("//:pyproject.toml"),
        allow_single_file = True,
    ),
    "_script": attr.label(
        default = Label("//bazel/lint:format.py"),
        allow_single_file = True,
    ),
}

_RUFF_TEST_TOOLCHAINS = [
    "//bazel/toolchains/ruff:toolchain_type",
    "@rules_python//python:toolchain_type",
]

ruff_check_test = rule(
    implementation = _ruff_check_test_impl,
    test = True,
    attrs = _RUFF_TEST_ATTRS,
    toolchains = _RUFF_TEST_TOOLCHAINS,
)

ruff_format_test = rule(
    implementation = _ruff_format_test_impl,
    test = True,
    attrs = _RUFF_TEST_ATTRS,
    toolchains = _RUFF_TEST_TOOLCHAINS,
)
