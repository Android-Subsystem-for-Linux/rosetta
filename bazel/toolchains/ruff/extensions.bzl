"""Bzlmod extension provisioning pinned Ruff binaries lazily per execution platform."""

load("//bazel/toolchains:prebuilt_binary.bzl", "create_prebuilt_binary_extension")

_PINNED_SHA256 = {
    "0.17.8": {
        "darwin_arm64": "4a03725c823daa642e533db3a50b8d76b11149626ec39b0bcc1ad4b356704f5b",
        "darwin_amd64": "5e195932481573e33ff329a081bf115d0f6aa551d81375810e6a23dcdedf6fb4",
        "linux_amd64": "fdd7fac9ac7658db5c045c6683438e08e3f524f9bad68ed7e898b96e3915b96e",
        "linux_arm64": "4c2f3c40d424e66fb888fad9b4fdae1f08459f45ddd09bb5b517cbdeac41e2aa",
        "windows_amd64": "ed862f3aa59beac013c20006dc283b2b8db9ffe2eae04d2fbe36e2ada9c2bed0",
        "windows_arm64": "fddc23e264ebc264a3cb9bd756de5790aebf207537a21c29b135e8895dedf6b3",
    },
}

_TARGETS = {
    "darwin_arm64": ("aarch64-apple-darwin", "tar.gz", "ruff", True),
    "darwin_amd64": ("x86_64-apple-darwin", "tar.gz", "ruff", True),
    "linux_amd64": ("x86_64-unknown-linux-musl", "tar.gz", "ruff", True),
    "linux_arm64": ("aarch64-unknown-linux-musl", "tar.gz", "ruff", True),
    "windows_amd64": ("x86_64-pc-windows-msvc", "zip", "ruff.exe", False),
    "windows_arm64": ("aarch64-pc-windows-msvc", "zip", "ruff.exe", False),
}

def _platform_specs(version):
    specs = {}
    for key, (triple, ext, binary, has_prefix) in _TARGETS.items():
        prefix = "ruff-" + triple
        asset = "{prefix}.{ext}".format(prefix = prefix, ext = ext)
        specs[key] = {
            "archive": True,
            "asset": asset,
            "binary": binary,
            "strip_prefix": prefix if has_prefix else "",
            "url": "https://github.com/astral-sh/ruff/releases/download/{v}/{a}".format(
                v = version,
                a = asset,
            ),
        }
    return specs

ruff = create_prebuilt_binary_extension(
    tool_name = "ruff",
    repo_prefix = "ruff",
    platform_specs = _platform_specs,
    pinned_sha256 = _PINNED_SHA256,
)
