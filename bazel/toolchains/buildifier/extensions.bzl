"""Bzlmod extension provisioning pinned Buildifier binaries lazily per execution platform."""

_PLATFORM_SPECS = {
    "darwin_arm64": ("buildifier-darwin-arm64", "buildifier"),
    "darwin_amd64": ("buildifier-darwin-amd64", "buildifier"),
    "linux_amd64": ("buildifier-linux-amd64", "buildifier"),
    "linux_arm64": ("buildifier-linux-arm64", "buildifier"),
    "windows_amd64": ("buildifier-windows-amd64.exe", "buildifier.exe"),
    "windows_arm64": ("buildifier-windows-arm64.exe", "buildifier.exe"),
}

_PINNED_SHA256 = {
    "10.3.0": {
        "darwin_arm64": "acd6c073fe7fba522e01493d624bef9ce10fb9792fc49edf8447a8e17983b2ac",
        "darwin_amd64": "3a1d2225c7f7c98a0056b854b6bb7dd284d26dc100f49ccdbbc3a68365fcf38c",
        "linux_amd64": "5593d3228f4b1d81a43d6f9672dccd9c09bb760352e5c990250475f03f541e0a",
        "linux_arm64": "fd1aac1714bd0beb9a905b780151e305ec550f0acf2e039677015f06703dea25",
        "windows_amd64": "65e88c94e1c332d7db7853f8c6e017af70970d732eaa0df5062af4e2992fbab3",
        "windows_arm64": "bfe33b852eec55b5e2903effb036d78cd10c3e5dd070376ad9434719eef1f6de",
    },
}

def _buildifier_repo_impl(rctx):
    asset, bin_name = _PLATFORM_SPECS[rctx.attr.platform]
    url = "https://github.com/bazel-contrib/buildtools/releases/download/v{v}/{a}".format(
        v = rctx.attr.version,
        a = asset,
    )
    rctx.download(
        url = url,
        sha256 = rctx.attr.sha256,
        executable = True,
        output = bin_name,
    )
    rctx.file(
        "BUILD.bazel",
        content = """load("{toolchain_bzl}", "binary_toolchain")

package(default_visibility = ["//visibility:public"])

exports_files(["{bin}"])

binary_toolchain(
    name = "toolchain_impl",
    binary = "{bin}",
)
""".format(
            toolchain_bzl = str(rctx.attr._toolchain_bzl),
            bin = bin_name,
        ),
        executable = False,
    )

_buildifier_repo = repository_rule(
    implementation = _buildifier_repo_impl,
    attrs = {
        "platform": attr.string(mandatory = True),
        "version": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
    },
)

def _buildifier_ext_impl(mctx):
    version = None
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.toolchain:
            if version != None:
                fail("buildifier.toolchain may only be declared once")
            version = tag.version
    if not version:
        fail("buildifier.toolchain(version = ...) is required in root MODULE.bazel")

    sha256s = _PINNED_SHA256.get(version)
    if not sha256s:
        fail("Unsupported buildifier version '{}' (add verified SHA-256 table in extensions.bzl)".format(version))

    for key in _PLATFORM_SPECS:
        _buildifier_repo(
            name = "buildifier_" + key,
            platform = key,
            version = version,
            sha256 = sha256s[key],
        )
    return mctx.extension_metadata(reproducible = True)

buildifier = module_extension(
    implementation = _buildifier_ext_impl,
    tag_classes = {
        "toolchain": tag_class(attrs = {
            "version": attr.string(mandatory = True),
        }),
    },
)
