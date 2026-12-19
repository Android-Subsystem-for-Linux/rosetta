"""Exposes the toolchain-resolved (prebuilt) protoc executable for Rust build scripts.

Uses an incoming transition to re-apply `@protobuf//bazel/toolchains:prefer_prebuilt_protoc`
because Bazel's `exec` transition drops Starlark flags, which would otherwise trigger a full
from-source C++ build of `protoc` + `abseil-cpp` when referenced via `cargo_build_script.tools`.
"""

def _prefer_prebuilt_protoc_impl(_settings, _attr):
    return {"@protobuf//bazel/toolchains:prefer_prebuilt_protoc": True}

_prefer_prebuilt_protoc = transition(
    implementation = _prefer_prebuilt_protoc_impl,
    inputs = [],
    outputs = ["@protobuf//bazel/toolchains:prefer_prebuilt_protoc"],
)

def _resolved_protoc_impl(ctx):
    tc = ctx.toolchains["@protobuf//bazel/private:proto_toolchain_type"]
    exe = tc.proto.proto_compiler.executable
    out = ctx.actions.declare_file(ctx.label.name + (".exe" if exe.extension == "exe" else ""))
    ctx.actions.symlink(
        output = out,
        target_file = exe,
        is_executable = True,
    )
    return [
        DefaultInfo(
            files = depset([out]),
            executable = out,
            runfiles = ctx.runfiles(files = [exe]),
        ),
    ]

resolved_protoc = rule(
    implementation = _resolved_protoc_impl,
    attrs = {
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    cfg = _prefer_prebuilt_protoc,
    executable = True,
    toolchains = ["@protobuf//bazel/private:proto_toolchain_type"],
)

PROTOC_COMMON_ATTRS = {
    "_protoc": attr.label(
        default = Label("//bazel/rules:protoc"),
        executable = True,
        cfg = "exec",
    ),
    "_wkt_protos": attr.label(
        default = Label("@protobuf//:well_known_type_protos"),
        allow_files = True,
    ),
}

def collect_wkt_proto_roots(wkt_proto_files):
    """Returns deduplicated `-I` include roots containing `google/protobuf/*.proto`."""
    roots = []
    seen = {}
    for f in wkt_proto_files:
        idx = f.path.find("/google/protobuf/")
        if idx > 0:
            root = f.path[:idx]
            if root not in seen:
                seen[root] = True
                roots.append(root)
    return roots
