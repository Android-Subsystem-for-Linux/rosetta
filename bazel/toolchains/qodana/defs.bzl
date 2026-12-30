"""Multi-platform Bazel toolchain unpacking a self-contained Qodana JVM Community distribution."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load("//bazel/toolchains:prebuilt_binary.bzl", "PREBUILT_EXEC_PLATFORMS")

_PREINSTALLED_QODANA_HOME = "/opt/qodana"

QodanaToolchainInfo = provider(
    doc = "Unpacked Qodana JVM Community home TreeArtifact (or preinstalled container path) for the active execution platform.",
    fields = {
        "home": "TreeArtifact Directory containing the unpacked Qodana distribution, or None when preinstalled in the RBE image.",
        "preinstalled_home": "Absolute preinstalled Qodana directory inside the RBE image when home is None.",
    },
)

def _qodana_toolchain_impl(ctx):
    if ctx.attr.preinstalled:
        rbe_image = ctx.attr._rbe_qodana_image[BuildSettingInfo].value.strip()
        preinstalled_home = rbe_image if rbe_image.startswith("/") else _PREINSTALLED_QODANA_HOME
        return [
            platform_common.ToolchainInfo(
                qodana = QodanaToolchainInfo(
                    home = None,
                    preinstalled_home = preinstalled_home,
                ),
            ),
        ]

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
            qodana = QodanaToolchainInfo(
                home = out_dir,
                preinstalled_home = "",
            ),
        ),
    ]

_qodana_toolchain = rule(
    implementation = _qodana_toolchain_impl,
    attrs = {
        "archive": attr.label(allow_single_file = True),
        "preinstalled": attr.bool(default = False),
        "_extractor": attr.label(
            default = Label("//bazel/toolchains/qodana:extract_qodana"),
            executable = True,
            cfg = "exec",
        ),
        "_rbe_qodana_image": attr.label(
            default = Label("//bazel/platforms:rbe_qodana_image"),
        ),
    },
)

def qodana_toolchains(name, repo_prefix):
    """Declares a toolchain_type plus RBE (extracted & preinstalled) and 6-platform local Qodana toolchains."""
    native.toolchain_type(name = name)
    _qodana_toolchain(
        name = "toolchain_impl_rbe_linux_amd64_preinstalled",
        preinstalled = True,
    )
    native.toolchain(
        name = "toolchain_rbe_linux_amd64_preinstalled",
        exec_compatible_with = PREBUILT_EXEC_PLATFORMS["linux_amd64"] + [
            "//bazel/platforms:rbe",
            "//bazel/platforms:qodana_preinstalled",
        ],
        toolchain = ":toolchain_impl_rbe_linux_amd64_preinstalled",
        toolchain_type = ":" + name,
    )
    _qodana_toolchain(
        name = "toolchain_impl_rbe_linux_amd64",
        archive = "@{}_linux_amd64//file".format(repo_prefix),
        preinstalled = False,
    )
    native.toolchain(
        name = "toolchain_rbe_linux_amd64",
        exec_compatible_with = PREBUILT_EXEC_PLATFORMS["linux_amd64"] + [
            "//bazel/platforms:rbe",
            "//bazel/platforms:qodana_extracted",
        ],
        target_settings = ["//bazel/platforms:rbe_qodana_image_unset"],
        toolchain = ":toolchain_impl_rbe_linux_amd64",
        toolchain_type = ":" + name,
    )
    for key, constraints in PREBUILT_EXEC_PLATFORMS.items():
        impl_name = "toolchain_impl_" + key
        _qodana_toolchain(
            name = impl_name,
            archive = "@{}_{}//file".format(repo_prefix, key),
            preinstalled = False,
        )
        native.toolchain(
            name = "toolchain_" + key,
            exec_compatible_with = constraints + ["//bazel/platforms:local"],
            toolchain = ":" + impl_name,
            toolchain_type = ":" + name,
        )
