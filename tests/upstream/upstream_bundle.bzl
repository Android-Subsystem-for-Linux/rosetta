"""Platform transition helpers for upstream gVisor syscall test bundles."""

load("//bazel/rules:transitions.bzl", "make_single_file_rule", "strip_external_repo_prefix")

def _upstream_transition_impl(_settings, attr):
    return {
        "//command_line_option:platforms": str(attr.platform),
        "//command_line_option:compilation_mode": "fastbuild",
        "//command_line_option:cxxopt": ["-std=c++17"],
        "//command_line_option:stamp": False,
        "@io_bazel_rules_go//go/config:pure": True,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
    }

_upstream_transition = transition(
    implementation = _upstream_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:cxxopt",
        "//command_line_option:stamp",
        "@io_bazel_rules_go//go/config:pure",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

upstream_target_binary = make_single_file_rule(
    _upstream_transition,
    extra_attrs = {
        "platform": attr.label(mandatory = True),
    },
    executable = True,
)

def _upstream_filegroup_impl(ctx):
    outs = []
    seen = {}
    for target in ctx.attr.srcs:
        for src in target.files.to_list():
            rel = strip_external_repo_prefix(src)
            if rel in seen:
                continue
            seen[rel] = True
            out = ctx.actions.declare_file(ctx.label.name + "/" + rel)
            ctx.actions.symlink(
                output = out,
                target_file = src,
                is_executable = True,
            )
            outs.append(out)
    return [DefaultInfo(files = depset(outs))]

upstream_transitioned_files = rule(
    implementation = _upstream_filegroup_impl,
    attrs = {
        "srcs": attr.label_list(
            mandatory = True,
            cfg = _upstream_transition,
        ),
        "platform": attr.label(mandatory = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
