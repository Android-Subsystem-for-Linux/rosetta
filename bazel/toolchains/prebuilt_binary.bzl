"""Generic Bzlmod extension and toolchain helpers for multi-platform prebuilt execution binaries."""

PREBUILT_EXEC_PLATFORMS = {
    "darwin_arm64": [
        "@platforms//os:macos",
        "@platforms//cpu:aarch64",
    ],
    "darwin_amd64": [
        "@platforms//os:macos",
        "@platforms//cpu:x86_64",
    ],
    "linux_amd64": [
        "@platforms//os:linux",
        "@platforms//cpu:x86_64",
    ],
    "linux_arm64": [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
    ],
    "windows_amd64": [
        "@platforms//os:windows",
        "@platforms//cpu:x86_64",
    ],
    "windows_arm64": [
        "@platforms//os:windows",
        "@platforms//cpu:aarch64",
    ],
}

def _prebuilt_binary_repo_impl(rctx):
    if rctx.attr.archive:
        rctx.download_and_extract(
            url = rctx.attr.url,
            sha256 = rctx.attr.sha256,
            stripPrefix = rctx.attr.strip_prefix,
        )
    else:
        rctx.download(
            url = rctx.attr.url,
            sha256 = rctx.attr.sha256,
            executable = True,
            output = rctx.attr.binary_name,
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
            bin = rctx.attr.binary_name,
        ),
        executable = False,
    )

prebuilt_binary_repo = repository_rule(
    implementation = _prebuilt_binary_repo_impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "binary_name": attr.string(mandatory = True),
        "archive": attr.bool(default = False),
        "strip_prefix": attr.string(default = ""),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
    },
)

def _fetch_checksums(mctx, tool_name, version, checksums_url, specs):
    out = "{}-{}-checksums.txt".format(tool_name, version)
    mctx.download(url = checksums_url, output = out)
    by_asset = {}
    for raw in mctx.read(out).splitlines():
        parts = [p for p in raw.strip().replace("\t", " ").split(" ") if p]
        if len(parts) >= 2:
            by_asset[parts[1]] = parts[0].lower()

    sha256s = {}
    for key, spec in specs.items():
        asset = spec["asset"]
        digest = by_asset.get(asset)
        if not digest:
            fail("Missing checksum for {} in {}".format(asset, checksums_url))
        sha256s[key] = digest
    return sha256s

def create_prebuilt_binary_extension(
        tool_name,
        repo_prefix,
        platform_specs,
        pinned_sha256 = None,
        checksums_url_template = None):
    """Creates a Bzlmod module_extension provisioning a prebuilt binary across execution platforms."""

    def _ext_impl(mctx):
        version = None
        for mod in mctx.modules:
            if not mod.is_root:
                continue
            for tag in mod.tags.toolchain:
                if version != None:
                    fail("{}.toolchain may only be declared once".format(tool_name))
                version = tag.version
        if not version:
            fail("{}.toolchain(version = ...) is required in root MODULE.bazel".format(tool_name))

        specs = platform_specs(version)
        if pinned_sha256 != None:
            sha256s = pinned_sha256.get(version)
            if not sha256s:
                fail("Unsupported {} version '{}' (add verified SHA-256 table)".format(tool_name, version))
            facts = None
        elif checksums_url_template != None:
            sha256s = mctx.facts.get(version)
            if not sha256s:
                sha256s = _fetch_checksums(
                    mctx,
                    tool_name,
                    version,
                    checksums_url_template.format(version = version),
                    specs,
                )
            facts = {version: sha256s}
        else:
            fail("{}: either pinned_sha256 or checksums_url_template is required".format(tool_name))

        for key, spec in specs.items():
            prebuilt_binary_repo(
                name = "{}_{}".format(repo_prefix, key),
                url = spec["url"],
                sha256 = sha256s[key],
                binary_name = spec["binary"],
                archive = spec.get("archive", False),
                strip_prefix = spec.get("strip_prefix", ""),
            )

        if facts != None:
            return mctx.extension_metadata(reproducible = True, facts = facts)
        return mctx.extension_metadata(reproducible = True)

    return module_extension(
        implementation = _ext_impl,
        tag_classes = {
            "toolchain": tag_class(attrs = {
                "version": attr.string(mandatory = True),
            }),
        },
    )

def prebuilt_binary_toolchains(name, repo_prefix, platforms = PREBUILT_EXEC_PLATFORMS):
    """Declares a toolchain_type and execution-platform toolchains for a prebuilt binary."""
    native.toolchain_type(name = name)
    for key, constraints in platforms.items():
        native.toolchain(
            name = "toolchain_" + key,
            exec_compatible_with = constraints,
            toolchain = "@{}_{}//:toolchain_impl".format(repo_prefix, key),
            toolchain_type = ":" + name,
        )
