"""Generic CcInfo rule linking shared libraries from a Bazel sysroot without _solib RPATH pollution."""

load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")

def _sysroot_shared_libs_impl(ctx):
    lib_dir = ctx.file.sysroot_marker.dirname + "/" + ctx.attr.lib_subdir
    user_link_flags = [
        "-L" + lib_dir,
        "-Wl,-rpath-link," + lib_dir,
        "-Wl,--as-needed",
    ] + ["-l:" + soname for soname in ctx.attr.libs]

    linker_input = cc_common.create_linker_input(
        owner = ctx.label,
        user_link_flags = depset(user_link_flags),
        additional_inputs = depset(ctx.files.sysroot),
    )
    linking_context = cc_common.create_linking_context(
        linker_inputs = depset([linker_input]),
    )
    return [CcInfo(linking_context = linking_context)]

sysroot_shared_libs = rule(
    implementation = _sysroot_shared_libs_impl,
    attrs = {
        "sysroot": attr.label(mandatory = True, allow_files = True),
        "sysroot_marker": attr.label(mandatory = True, allow_single_file = True),
        "lib_subdir": attr.string(default = "usr/lib/aarch64-linux-gnu"),
        "libs": attr.string_list(mandatory = True),
    },
    provides = [CcInfo],
)
