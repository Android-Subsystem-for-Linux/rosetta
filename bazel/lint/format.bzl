"""Workspace-wide formatter runnable (`bazel run //bazel/lint:format`) and format/lint test rules."""

load(":common.bzl", "to_runfiles_path", "write_runfiles_python_wrapper")

def _workspace_formatter_impl(ctx):
    go_sdk = ctx.toolchains["@io_bazel_rules_go//go:toolchain"].sdk
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    buildifier_bin = ctx.toolchains["//bazel/toolchains/buildifier:toolchain_type"].binary
    ruff_bin = ctx.toolchains["//bazel/toolchains/ruff:toolchain_type"].binary

    go_rf = to_runfiles_path(go_sdk.go.short_path)
    gofmt_rf = go_rf.rsplit("/", 1)[0] + "/gofmt" + (".exe" if go_sdk.go.basename.endswith(".exe") else "")

    wrapper = write_runfiles_python_wrapper(
        ctx,
        py_exe,
        ctx.file._script,
        [
            '--rustfmt "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ctx.executable._rustfmt.short_path)),
            '--gofmt "$RUNFILES_DIR/{}"'.format(gofmt_rf),
            '--clang-format "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ctx.file._clang_format.short_path)),
            '--ktlint "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ctx.executable._ktlint.short_path)),
            '--buildifier "$RUNFILES_DIR/{}"'.format(to_runfiles_path(buildifier_bin.short_path)),
            '--ruff "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ruff_bin.short_path)),
        ],
        pass_through = True,
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file._walk_config,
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
        "_walk_config": attr.label(default = Label("//bazel/lint:starlark_walk.json"), allow_single_file = True),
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
    arg_lines = [
        "--check-clang-format",
        '--clang-format "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ndk.clang_format.short_path)),
        "--",
    ] + ['"$RUNFILES_DIR/{}"'.format(to_runfiles_path(f.short_path)) for f in src_files]
    wrapper = write_runfiles_python_wrapper(ctx, py_exe, ctx.file._script, arg_lines)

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
    manifest_rf = to_runfiles_path(manifest.short_path)

    arg_lines = [
        "--check-buildifier",
        '--buildifier "$RUNFILES_DIR/{}"'.format(to_runfiles_path(buildifier_bin.short_path)),
        '--manifest "$RUNFILES_DIR/{}"'.format(manifest_rf),
    ]
    if ctx.attr.warnings:
        arg_lines.append('--buildifier-warnings="{}"'.format(ctx.attr.warnings))
    arg_lines.append('--repo-dir "$(dirname "$RUNFILES_DIR/{}")"'.format(manifest_rf))

    wrapper = write_runfiles_python_wrapper(ctx, py_exe, ctx.file._script, arg_lines)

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
        content = "\n".join([to_runfiles_path(f.short_path) for f in src_files]) + "\n",
    )

    wrapper = write_runfiles_python_wrapper(
        ctx,
        py_exe,
        ctx.file._script,
        [
            check_flag,
            '--ruff "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ruff_bin.short_path)),
            '--ruff-config "$RUNFILES_DIR/{}"'.format(to_runfiles_path(ctx.file.config.short_path)),
            '--files-list "$RUNFILES_DIR/{}"'.format(to_runfiles_path(files_manifest.short_path)),
        ],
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
