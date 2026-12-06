"""Workspace-wide formatter runnable (`bazel run //bazel/lint:format`) driving rustfmt, gofmt, clang-format, and ktlint."""

def _workspace_formatter_impl(ctx):
    go_sdk = ctx.toolchains["@io_bazel_rules_go//go:toolchain"].sdk
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    rustfmt_rloc = ctx.executable._rustfmt.short_path
    clang_fmt_rloc = ctx.file._clang_format.short_path
    ktlint_rloc = ctx.executable._ktlint.short_path
    script_rloc = ctx.file._script.short_path

    # Convert short_path (which may start with ../<repo>/) to runfiles path relative to _main or external root.
    def _to_rf(sp):
        if sp.startswith("../"):
            return sp[3:]
        return "_main/" + sp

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
    "$@"
""".format(
            py_exe = py_exe,
            script = _to_rf(script_rloc),
            rustfmt = _to_rf(rustfmt_rloc),
            gofmt = gofmt_rf,
            clang_fmt = _to_rf(clang_fmt_rloc),
            ktlint = _to_rf(ktlint_rloc),
        ),
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file._clang_format,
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
        "@io_bazel_rules_go//go:toolchain",
        "@rules_python//python:toolchain_type",
    ],
)
