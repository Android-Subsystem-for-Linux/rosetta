"""Bzlmod extension provisioning pinned golangci-lint binaries lazily per execution platform."""

load("//bazel/toolchains:prebuilt_binary.bzl", "create_prebuilt_binary_extension")

_TARGETS = {
    "darwin_arm64": ("darwin-arm64", "tar.gz", "golangci-lint"),
    "darwin_amd64": ("darwin-amd64", "tar.gz", "golangci-lint"),
    "linux_amd64": ("linux-amd64", "tar.gz", "golangci-lint"),
    "linux_arm64": ("linux-arm64", "tar.gz", "golangci-lint"),
    "windows_amd64": ("windows-amd64", "zip", "golangci-lint.exe"),
    "windows_arm64": ("windows-arm64", "zip", "golangci-lint.exe"),
}

def _platform_specs(version):
    specs = {}
    for key, (slug, ext, binary) in _TARGETS.items():
        prefix = "golangci-lint-{v}-{slug}".format(v = version, slug = slug)
        asset = "{prefix}.{ext}".format(prefix = prefix, ext = ext)
        specs[key] = {
            "archive": True,
            "asset": asset,
            "binary": binary,
            "strip_prefix": prefix,
            "url": "https://github.com/golangci/golangci-lint/releases/download/v{v}/{a}".format(
                v = version,
                a = asset,
            ),
        }
    return specs

golangci = create_prebuilt_binary_extension(
    tool_name = "golangci",
    repo_prefix = "golangci_lint",
    platform_specs = _platform_specs,
    checksums_url_template = "https://github.com/golangci/golangci-lint/releases/download/v{version}/golangci-lint-{version}-checksums.txt",
)
