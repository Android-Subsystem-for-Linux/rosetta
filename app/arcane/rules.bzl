"""Build a single optimized, stamped Linux ARM64 image for all APK variants."""

def _arcane_transition_impl(_settings, _attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:linux_arm64_musl",
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:stamp": True,
        "@arcane//backend/frontend:dist_source": "//app/arcane:ui_dist",
        "@arcane//backend/frontend:frontend_overlay": "//app/arcane:grpcjsb_overlay",
        "@rules_rust//rust/settings:extra_rustc_flags": [],
    }

_arcane_transition = transition(
    implementation = _arcane_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@arcane//backend/frontend:dist_source",
        "@arcane//backend/frontend:frontend_overlay",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _arcane_image_impl(ctx):
    target = ctx.attr.src[0]
    return [
        target[DefaultInfo],
        target[OutputGroupInfo],
    ]

arcane_image = rule(
    implementation = _arcane_image_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            cfg = _arcane_transition,
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
