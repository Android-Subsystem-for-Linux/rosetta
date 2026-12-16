"""Transition helper to cross-build smoke targets on a declared platform."""

def _platform_transition_impl(_settings, attr):
    return {"//command_line_option:platforms": str(attr.platform)}

_platform_transition = transition(
    implementation = _platform_transition_impl,
    inputs = [],
    outputs = ["//command_line_option:platforms"],
)

def _platform_target_impl(ctx):
    files = depset(transitive = [dep[DefaultInfo].files for dep in ctx.attr.actual])
    return [DefaultInfo(files = files)]

platform_target = rule(
    implementation = _platform_target_impl,
    attrs = {
        "actual": attr.label(cfg = _platform_transition, mandatory = True),
        "platform": attr.label(mandatory = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
