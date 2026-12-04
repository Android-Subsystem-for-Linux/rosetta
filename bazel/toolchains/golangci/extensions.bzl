"""Bzlmod extension provisioning the golangci-lint host binary by version via official checksums."""

_PLATFORM_SPECS = {
    "darwin_arm64": ("darwin-arm64", "tar.gz", "golangci-lint"),
    "darwin_amd64": ("darwin-amd64", "tar.gz", "golangci-lint"),
    "linux_amd64": ("linux-amd64", "tar.gz", "golangci-lint"),
    "linux_arm64": ("linux-arm64", "tar.gz", "golangci-lint"),
    "windows_amd64": ("windows-amd64", "zip", "golangci-lint.exe"),
    "windows_arm64": ("windows-arm64", "zip", "golangci-lint.exe"),
}

def _host_key(rctx):
    os_name = rctx.os.name.lower()
    arch = rctx.os.arch.lower()
    if "mac" in os_name or "darwin" in os_name:
        os_key = "darwin"
    elif "win" in os_name:
        os_key = "windows"
    else:
        os_key = "linux"
    if arch in ("aarch64", "arm64"):
        arch_key = "arm64"
    elif arch in ("amd64", "x86_64"):
        arch_key = "amd64"
    else:
        fail("Unsupported host architecture for golangci-lint: {}".format(arch))
    return "{}_{}".format(os_key, arch_key)

def _golangci_repo_impl(rctx):
    key = _host_key(rctx)
    slug, ext, bin_name = _PLATFORM_SPECS[key]
    version = rctx.attr.version
    strip_prefix = "golangci-lint-{v}-{slug}".format(v = version, slug = slug)
    archive = "{prefix}.{ext}".format(prefix = strip_prefix, ext = ext)
    url = "https://github.com/golangci/golangci-lint/releases/download/v{v}/{a}".format(
        v = version,
        a = archive,
    )
    rctx.download_and_extract(
        url = url,
        sha256 = rctx.attr.sha256s[key],
        stripPrefix = strip_prefix,
    )
    alias_block = "" if bin_name == "golangci-lint" else """
alias(
    name = "golangci-lint",
    actual = "{bin}",
)
""".format(bin = bin_name)
    rctx.file(
        "BUILD.bazel",
        content = """package(default_visibility = ["//visibility:public"])

exports_files(["{bin}"])
{alias_block}""".format(bin = bin_name, alias_block = alias_block),
        executable = False,
    )

_golangci_repo = repository_rule(
    implementation = _golangci_repo_impl,
    attrs = {
        "version": attr.string(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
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

    _golangci_repo(
        name = "golangci_lint",
        version = version,
        sha256s = sha256s,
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
