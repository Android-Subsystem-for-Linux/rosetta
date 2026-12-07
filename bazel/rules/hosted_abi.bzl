"""Starlark rule generating hosted_arm64.rs from android/arm64 systrap GoArchives."""

load("@io_bazel_rules_go//go:def.bzl", "GoArchive", "go_context", "go_rule")

def _android_arm64_go_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:android_arm64_api29",
        "//command_line_option:compilation_mode": "fastbuild",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
        "@io_bazel_rules_go//go/config:tags": list(attr.gotags),
    }

_android_arm64_go_transition = transition(
    implementation = _android_arm64_go_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
        "@io_bazel_rules_go//go/config:tags",
    ],
)

def _hosted_abi_rs_impl(ctx):
    go = go_context(ctx)
    stdlib_pkg = go.stdlib.root_file
    out = ctx.actions.declare_file(ctx.attr.out)

    systrap_arc = ctx.attr.systrap[GoArchive]
    sysmsg_arc = ctx.attr.sysmsg[GoArchive]

    systrap_srcs = [f for f in systrap_arc.data.srcs if f.extension == "go"]
    sysmsg_srcs = [f for f in sysmsg_arc.data.srcs if f.extension == "go"]
    if not systrap_srcs or not sysmsg_srcs:
        fail("hosted_abi_rs requires Go sources in systrap and sysmsg")

    exports = {}
    export_files = []
    for arc in (systrap_arc, sysmsg_arc):
        for item in arc.transitive.to_list():
            if item.importpath and item.export_file and item.importpath not in exports:
                exports[item.importpath] = item.export_file
                export_files.append(item.export_file)

    args = ctx.actions.args()
    args.add("-systrap-dir", systrap_srcs[0].dirname)
    args.add("-sysmsg-dir", sysmsg_srcs[0].dirname)
    args.add("-stdlib-pkg-dir", stdlib_pkg.path)
    args.add("-out", out.path)
    for imp_path in sorted(exports.keys()):
        args.add("-export", "{}={}".format(imp_path, exports[imp_path].path))

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = depset(
            direct = systrap_srcs + sysmsg_srcs + export_files,
            transitive = [go.stdlib.libs],
        ),
        outputs = [out],
        mnemonic = "HostedAbiRs",
        progress_message = "Generating systrap hosted_arm64.rs layout constants",
    )
    return [DefaultInfo(files = depset([out]))]

hosted_abi_rs = go_rule(
    implementation = _hosted_abi_rs_impl,
    cfg = _android_arm64_go_transition,
    attrs = {
        "systrap": attr.label(mandatory = True, providers = [GoArchive]),
        "sysmsg": attr.label(mandatory = True, providers = [GoArchive]),
        "out": attr.string(default = "hosted_arm64.rs"),
        "gotags": attr.string_list(default = []),
        "_go_context_data": attr.label(
            default = Label("@io_bazel_rules_go//:go_context_data"),
        ),
        "_tool": attr.label(
            default = Label("//tools/hosted-abi:hosted_abi_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
