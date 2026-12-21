"""Generic Bazel test rule running cross-compiled ARM64 test binaries under prebuilt qemu-user."""

load(":starlark_utils.bzl", "to_runfiles_path")

def _qemu_target_transition_impl(settings, attr):
    mode = attr.compilation_mode if attr.compilation_mode else settings["//command_line_option:compilation_mode"]
    return {
        "//command_line_option:platforms": [attr.platform],
        "//command_line_option:compilation_mode": mode,
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
    }

_qemu_target_transition = transition(
    implementation = _qemu_target_transition_impl,
    inputs = ["//command_line_option:compilation_mode"],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _shell_quote(value):
    return "'" + value.replace("'", "'\"'\"'") + "'"

def _qemu_user_test_impl(ctx):
    src = ctx.attr.src[0]
    test_bin = src[DefaultInfo].files_to_run.executable
    if test_bin == None:
        fail("qemu_user_test {}: src {} has no executable output".format(ctx.label, src.label))

    qemu = ctx.file.qemu
    qemu_rloc = to_runfiles_path(qemu.short_path)
    test_rloc = to_runfiles_path(test_bin.short_path)

    runfiles_list = [qemu, test_bin]
    env_lines = [
        # Disable rules_go bzltestutil self-reexec (which invokes host execve on the ARM64 binary).
        "export GO_TEST_WRAP=0",
        'ROOT="${TEST_SRCDIR:-$0.runfiles}"',
    ]
    if ctx.file.sysroot_marker != None:
        runfiles_list.extend(ctx.files.sysroot)
        marker_rloc = to_runfiles_path(ctx.file.sysroot_marker.short_path)
        sysroot_dir = marker_rloc.rsplit("/", 1)[0]

        # Export QEMU_LD_PREFIX rather than passing -L so qemu-user child processes re-execed via
        # /proc/self/exe automatically inherit the target dynamic linker and sysroot.
        env_lines.append('export QEMU_LD_PREFIX="${{ROOT}}/{}"'.format(sysroot_dir))

    extra_args = " ".join([_shell_quote(a) for a in ctx.attr.test_args])
    cmd = 'exec "${{ROOT}}/{}" "${{ROOT}}/{}"'.format(qemu_rloc, test_rloc)
    if extra_args:
        cmd += " " + extra_args
    cmd += ' "$@"'

    runner = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = runner,
        content = "\n".join(["#!/bin/sh", "set -eu"] + env_lines + [cmd, ""]),
        is_executable = True,
    )

    runfiles = ctx.runfiles(files = runfiles_list).merge(src[DefaultInfo].default_runfiles)
    return [
        DefaultInfo(
            executable = runner,
            runfiles = runfiles,
        ),
    ]

_qemu_user_test = rule(
    implementation = _qemu_user_test_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            executable = True,
            cfg = _qemu_target_transition,
        ),
        "platform": attr.label(mandatory = True),
        "compilation_mode": attr.string(default = ""),
        "sysroot": attr.label(default = None),
        "sysroot_marker": attr.label(default = None, allow_single_file = True),
        "test_args": attr.string_list(default = []),
        "qemu": attr.label(
            default = Label("@qemu_user_linux_x86_64//:bin/qemu-aarch64"),
            allow_single_file = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    test = True,
)

def qemu_aarch64_test(
        name,
        src,
        platform = "//bazel/platforms:linux_arm64_gnu",
        compilation_mode = "",
        use_gnu_sysroot = False,
        test_args = [],
        target_compatible_with = None,
        **kwargs):
    """Runs an ARM64 test executable under prebuilt static qemu-aarch64 on Linux x86_64 / RBE."""
    if target_compatible_with == None:
        target_compatible_with = [
            "@platforms//os:linux",
            "@platforms//cpu:x86_64",
        ]
    sysroot = Label("@linux_arm64_gnu_sysroot//:glibc_runtime_libs") if use_gnu_sysroot else None
    sysroot_marker = Label("@linux_arm64_gnu_sysroot//:sysroot_marker") if use_gnu_sysroot else None
    _qemu_user_test(
        name = name,
        src = src,
        platform = platform,
        compilation_mode = compilation_mode,
        sysroot = sysroot,
        sysroot_marker = sysroot_marker,
        test_args = test_args,
        target_compatible_with = target_compatible_with,
        **kwargs,
    )
