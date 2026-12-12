"""Exposes C/C++ headers from CcInfo providers as DefaultInfo files for build scripts."""

load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")

def _cc_header_files_impl(ctx):
    headers = [dep[CcInfo].compilation_context.headers for dep in ctx.attr.deps]
    return [DefaultInfo(files = depset(transitive = headers))]

cc_header_files = rule(
    implementation = _cc_header_files_impl,
    attrs = {
        "deps": attr.label_list(
            mandatory = True,
            providers = [CcInfo],
        ),
    },
)
