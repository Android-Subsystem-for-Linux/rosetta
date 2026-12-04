"""Bzlmod extension provisioning pinned golangci-lint binaries lazily per execution platform."""

_PLATFORM_SPECS = {
    "darwin_arm64": ("darwin-arm64", "tar.gz", "golangci-lint"),
    "darwin_amd64": ("darwin-amd64", "tar.gz", "golangci-lint"),
    "linux_amd64": ("linux-amd64", "tar.gz", "golangci-lint"),
    "linux_arm64": ("linux-arm64", "tar.gz", "golangci-lint"),
    "windows_amd64": ("windows-amd64", "zip", "golangci-lint.exe"),
    "windows_arm64": ("windows-arm64", "zip", "golangci-lint.exe"),
}

def _golangci_repo_impl(rctx):
    slug, ext, bin_name = _PLATFORM_SPECS[rctx.attr.platform]
    version = rctx.attr.version
    strip_prefix = "golangci-lint-{v}-{slug}".format(v = version, slug = slug)
    archive = "{prefix}.{ext}".format(prefix = strip_prefix, ext = ext)
    url = "https://github.com/golangci/golangci-lint/releases/download/v{v}/{a}".format(
        v = version,
        a = archive,
    )
    rctx.download_and_extract(
        url = url,
        sha256 = rctx.attr.sha256,
        stripPrefix = strip_prefix,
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

_golangci_repo = repository_rule(
    implementation = _golangci_repo_impl,
    attrs = {
        "platform": attr.string(mandatory = True),
        "version": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
    },
)

def _fetch_checksums(mctx, version):
    url = "https://github.com/golangci/golangci-lint/releases/download/v{v}/golangci-lint-{v}-checksums.txt".format(
        v = version,
    )
    out = "golangci-lint-{}-checksums.txt".format(version)
    mctx.download(url = url, output = out)
    by_archive = {}
    for raw in mctx.read(out).splitlines():
        parts = [p for p in raw.strip().replace("\t", " ").split(" ") if p]
        if len(parts) >= 2:
            by_archive[parts[1]] = parts[0].lower()

    sha256s = {}
    for key, (slug, ext, _) in _PLATFORM_SPECS.items():
        archive = "golangci-lint-{v}-{slug}.{ext}".format(v = version, slug = slug, ext = ext)
        digest = by_archive.get(archive)
        if not digest:
            fail("Missing checksum for {} in {}".format(archive, url))
        sha256s[key] = digest
    return sha256s

def _golangci_ext_impl(mctx):
    version = None
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.toolchain:
            if version != None:
                fail("golangci.toolchain may only be declared once")
            version = tag.version
    if not version:
        fail("golangci.toolchain(version = ...) is required in root MODULE.bazel")

    sha256s = mctx.facts.get(version)
    if not sha256s:
        sha256s = _fetch_checksums(mctx, version)

    for key in _PLATFORM_SPECS:
        _golangci_repo(
            name = "golangci_lint_" + key,
            platform = key,
            version = version,
            sha256 = sha256s[key],
        )
    return mctx.extension_metadata(
        reproducible = True,
        facts = {version: sha256s},
    )

golangci = module_extension(
    implementation = _golangci_ext_impl,
    tag_classes = {
        "toolchain": tag_class(attrs = {
            "version": attr.string(mandatory = True),
        }),
    },
)
