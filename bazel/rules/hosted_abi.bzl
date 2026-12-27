"""Starlark rule generating Rust layout constants from an android/arm64 GoArchive."""

load("@io_bazel_rules_go//go:def.bzl", "GoArchive", "go_context", "go_rule")

def _android_arm64_go_transition_impl(_settings, attr):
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
    out_name = ctx.attr.out or (ctx.label.name + ".rs")
    out = ctx.actions.declare_file(out_name)

    wire_arc = ctx.attr.wire[GoArchive]
    wire_srcs = [f for f in wire_arc.data.srcs if f.extension == "go"]
    if not wire_srcs:
        fail("hosted_abi_rs requires Go sources in wire")

    exports = {}
    export_files = []
    for item in wire_arc.transitive.to_list():
        if item.importpath and item.export_file and item.importpath not in exports:
            exports[item.importpath] = item.export_file
            export_files.append(item.export_file)

    args = ctx.actions.args()
    args.add("-import-path", wire_arc.data.importpath)
    args.add("-stdlib-pkg-dir", stdlib_pkg.path)
    args.add("-out", out.path)
    for src in sorted(wire_srcs, key = lambda f: f.path):
        args.add("-src", src.path)
    for tag in ctx.attr.gotags:
        args.add("-tag", tag)
    for imp_path in sorted(exports.keys()):
        args.add("-export", "{}={}".format(imp_path, exports[imp_path].path))

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = depset(
            direct = wire_srcs + export_files,
            transitive = [go.stdlib.libs],
        ),
        outputs = [out],
        mnemonic = "HostedAbiRs",
        progress_message = "Generating hosted ABI layout constants",
    )
    return [DefaultInfo(files = depset([out]))]

hosted_abi_rs = go_rule(
    implementation = _hosted_abi_rs_impl,
    cfg = _android_arm64_go_transition,
    attrs = {
        "wire": attr.label(mandatory = True, providers = [GoArchive]),
        "out": attr.string(default = ""),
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
