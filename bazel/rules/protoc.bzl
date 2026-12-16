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
