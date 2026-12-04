"""Generic single-executable toolchain rule for cross-platform execution tools."""

def _binary_toolchain_impl(ctx):
    return [
        platform_common.ToolchainInfo(
            binary = ctx.file.binary,
        ),
    ]

binary_toolchain = rule(
    implementation = _binary_toolchain_impl,
    attrs = {
        "binary": attr.label(mandatory = True, allow_single_file = True),
    },
)
