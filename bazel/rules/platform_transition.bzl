"""Generic single-platform transition rule for cross-compiled targets."""

def _platform_transition_impl(settings, attr):
    mode = attr.compilation_mode if attr.compilation_mode else settings["//command_line_option:compilation_mode"]
    return {
        "//command_line_option:platforms": str(attr.platform),
        "//command_line_option:compilation_mode": mode,
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
    }

_platform_transition = transition(
    implementation = _platform_transition_impl,
    inputs = ["//command_line_option:compilation_mode"],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _platform_binary_impl(ctx):
    src = ctx.attr.src[0]
    src_files = src.files.to_list()
    if len(src_files) != 1:
        fail("platform_binary src {} must produce exactly 1 file, got {}".format(src.label, len(src_files)))
    in_file = src_files[0]
    out_name = ctx.attr.out if ctx.attr.out else ctx.label.name
    out = ctx.actions.declare_file(out_name)
    ctx.actions.symlink(
        output = out,
        target_file = in_file,
        is_executable = True,
    )
    return [DefaultInfo(
        files = depset([out]),
        executable = out,
    )]

platform_binary = rule(
    implementation = _platform_binary_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            cfg = _platform_transition,
        ),
        "platform": attr.label(mandatory = True),
        "compilation_mode": attr.string(default = ""),
        "out": attr.string(default = ""),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    executable = True,
)
