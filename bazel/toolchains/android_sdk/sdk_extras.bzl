"""Execution-platform-aware Android SDK supplementary headers toolchain."""

AndroidSdkExtrasInfo = provider(
    doc = "Resolved optional Android SDK platform headers for the active execution platform.",
    fields = ["libbinder_ndk_cpp_hdrs"],
)

def _android_sdk_extras_toolchain_impl(ctx):
    return [platform_common.ToolchainInfo(
        extras = AndroidSdkExtrasInfo(
            libbinder_ndk_cpp_hdrs = ctx.attr.libbinder_ndk_cpp_hdrs.files,
        ),
    )]

android_sdk_extras_toolchain = rule(
    implementation = _android_sdk_extras_toolchain_impl,
    attrs = {
        "libbinder_ndk_cpp_hdrs": attr.label(mandatory = True),
    },
)
