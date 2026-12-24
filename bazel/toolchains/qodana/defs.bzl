"""Multi-platform Bazel toolchain unpacking a self-contained Qodana JVM Community distribution."""

load("//bazel/toolchains:prebuilt_binary.bzl", "PREBUILT_EXEC_PLATFORMS")

QodanaToolchainInfo = provider(
    doc = "Unpacked Qodana JVM Community home TreeArtifact for the active execution platform.",
    fields = {
        "home": "TreeArtifact Directory containing the unpacked Qodana distribution.",
    },
)

def _qodana_toolchain_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name + "_home")
    ctx.actions.run(
        mnemonic = "ExtractQodana",
        progress_message = "Extracting Qodana distribution for %s" % ctx.label.name,
        executable = ctx.executable._extractor,
        arguments = [ctx.file.archive.path, out_dir.path],
        inputs = [ctx.file.archive],
        outputs = [out_dir],
    )
    return [
        platform_common.ToolchainInfo(
            qodana = QodanaToolchainInfo(home = out_dir),
        ),
    ]

_qodana_toolchain = rule(
    implementation = _qodana_toolchain_impl,
    attrs = {
        "archive": attr.label(mandatory = True, allow_single_file = True),
        "_extractor": attr.label(
            default = Label("//bazel/toolchains/qodana:extract_qodana"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def qodana_toolchains(name, repo_prefix):
    """Declares a toolchain_type and 6-platform execution toolchains for Qodana."""
    native.toolchain_type(name = name)
    for key, constraints in PREBUILT_EXEC_PLATFORMS.items():
        impl_name = "toolchain_impl_" + key
        _qodana_toolchain(
            name = impl_name,
            archive = "@{}_{}//file".format(repo_prefix, key),
        )
        native.toolchain(
            name = "toolchain_" + key,
            exec_compatible_with = constraints,
            toolchain = ":" + impl_name,
            toolchain_type = ":" + name,
        )
