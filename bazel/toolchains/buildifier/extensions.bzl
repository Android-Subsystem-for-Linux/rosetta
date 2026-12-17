"""Bzlmod extension provisioning pinned Buildifier binaries lazily per execution platform."""

load("//bazel/toolchains:prebuilt_binary.bzl", "create_prebuilt_binary_extension")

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

_ASSETS = {
    "darwin_arm64": ("buildifier-darwin-arm64", "buildifier"),
    "darwin_amd64": ("buildifier-darwin-amd64", "buildifier"),
    "linux_amd64": ("buildifier-linux-amd64", "buildifier"),
    "linux_arm64": ("buildifier-linux-arm64", "buildifier"),
    "windows_amd64": ("buildifier-windows-amd64.exe", "buildifier.exe"),
    "windows_arm64": ("buildifier-windows-arm64.exe", "buildifier.exe"),
}

def _platform_specs(version):
    return {
        key: {
            "asset": asset,
            "binary": binary,
            "url": "https://github.com/bazel-contrib/buildtools/releases/download/v{v}/{a}".format(
                v = version,
                a = asset,
            ),
        }
        for key, (asset, binary) in _ASSETS.items()
    }

buildifier = create_prebuilt_binary_extension(
    tool_name = "buildifier",
    repo_prefix = "buildifier",
    platform_specs = _platform_specs,
    pinned_sha256 = _PINNED_SHA256,
)
