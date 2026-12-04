"""Bzlmod extension provisioning pinned Buf CLI binaries lazily per execution platform."""

_PLATFORM_SPECS = {
    "darwin_arm64": ("buf-Darwin-arm64", "buf"),
    "darwin_x86_64": ("buf-Darwin-x86_64", "buf"),
    "linux_x86_64": ("buf-Linux-x86_64", "buf"),
    "linux_aarch64": ("buf-Linux-aarch64", "buf"),
    "windows_x86_64": ("buf-Windows-x86_64.exe", "buf.exe"),
    "windows_arm64": ("buf-Windows-arm64.exe", "buf.exe"),
}

def _buf_repo_impl(rctx):
    asset, bin_name = _PLATFORM_SPECS[rctx.attr.platform]
    url = "https://github.com/bufbuild/buf/releases/download/v{v}/{a}".format(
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

_buf_repo = repository_rule(
    implementation = _buf_repo_impl,
    attrs = {
        "platform": attr.string(mandatory = True),
        "version": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
    },
)

def _fetch_checksums(mctx, version):
    url = "https://github.com/bufbuild/buf/releases/download/v{v}/sha256.txt".format(v = version)
    out = "buf-{}-sha256.txt".format(version)
    mctx.download(url = url, output = out)
    by_asset = {}
    for raw in mctx.read(out).splitlines():
        parts = [p for p in raw.strip().replace("\t", " ").split(" ") if p]
        if len(parts) >= 2:
            by_asset[parts[1]] = parts[0].lower()

    sha256s = {}
    for key, (asset, _) in _PLATFORM_SPECS.items():
        digest = by_asset.get(asset)
        if not digest:
            fail("Missing checksum for {} in {}".format(asset, url))
        sha256s[key] = digest
    return sha256s

def _buf_ext_impl(mctx):
    version = None
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.toolchain:
            if version != None:
                fail("buf.toolchain may only be declared once")
            version = tag.version
    if not version:
        fail("buf.toolchain(version = ...) is required in root MODULE.bazel")

    sha256s = mctx.facts.get(version)
    if not sha256s:
        sha256s = _fetch_checksums(mctx, version)

    for key in _PLATFORM_SPECS:
        _buf_repo(
            name = "buf_" + key,
            platform = key,
            version = version,
            sha256 = sha256s[key],
        )
    return mctx.extension_metadata(
        reproducible = True,
        facts = {version: sha256s},
    )

buf = module_extension(
    implementation = _buf_ext_impl,
    tag_classes = {
        "toolchain": tag_class(attrs = {
            "version": attr.string(mandatory = True),
        }),
    },
)
