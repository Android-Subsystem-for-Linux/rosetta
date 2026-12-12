"""Bzlmod extension resolving SHA-256 digests into `MODULE.bazel.lock` facts for remote archives/files."""

load("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive", "http_file")

def _parse_sha256_text(text, source_url):
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        token = [p for p in line.replace("\t", " ").split(" ") if p][0].lower()
        if len(token) == 64 and all([c in "0123456789abcdef" for c in token.elems()]):
            return token
        fail("Invalid SHA-256 digest in {}: '{}'".format(source_url, token))
    fail("Empty SHA-256 file from {}".format(source_url))

def _resolve_sha256(mctx, facts, url, sha256_url, idx):
    cached = mctx.facts.get(url)
    if cached:
        facts[url] = cached
        return cached
    if sha256_url:
        out = "_sha256_{}.txt".format(idx)
        mctx.download(url = sha256_url, output = out)
        digest = _parse_sha256_text(mctx.read(out), sha256_url)
    else:
        res = mctx.download(url = url, output = "_probe_{}".format(idx))
        digest = res.sha256
    facts[url] = digest
    return digest

def _remote_deps_impl(mctx):
    facts = {}
    idx = 0
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.gradle_api:
            idx += 1
            properties = dict([line.split("=", 1) for line in mctx.read(tag.wrapper).splitlines() if "=" in line])
            url = properties["distributionUrl"].replace("\\:", ":")
            http_archive(
                name = tag.name,
                urls = [url],
                sha256 = _resolve_sha256(mctx, facts, url, url + ".sha256", idx),
                build_file_content = """
filegroup(
    name = "api",
    srcs = glob(["*/lib/gradle-*.jar", "*/lib/plugins/gradle-*.jar"]),
    visibility = ["//visibility:public"],
)
""",
            )
        for tag in mod.tags.archive:
            idx += 1
            sha256 = _resolve_sha256(mctx, facts, tag.url, tag.sha256_url, idx)
            http_archive(
                name = tag.name,
                build_file = tag.build_file,
                patch_args = ["-p{}".format(tag.patch_strip)] if tag.patches else [],
                patches = tag.patches,
                sha256 = sha256,
                strip_prefix = tag.strip_prefix,
                urls = [tag.url],
            )
        for tag in mod.tags.file:
            idx += 1
            sha256 = _resolve_sha256(mctx, facts, tag.url, tag.sha256_url, idx)
            http_file(
                name = tag.name,
                downloaded_file_path = tag.downloaded_file_path,
                executable = tag.executable,
                sha256 = sha256,
                urls = [tag.url],
            )
    return mctx.extension_metadata(reproducible = True, facts = facts)

remote_deps = module_extension(
    implementation = _remote_deps_impl,
    tag_classes = {
        "gradle_api": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "wrapper": attr.label(mandatory = True),
        }),
        "archive": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "url": attr.string(mandatory = True),
            "sha256_url": attr.string(default = ""),
            "strip_prefix": attr.string(default = ""),
            "build_file": attr.label(),
            "patches": attr.label_list(default = []),
            "patch_strip": attr.int(default = 1),
        }),
        "file": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "url": attr.string(mandatory = True),
            "sha256_url": attr.string(default = ""),
            "downloaded_file_path": attr.string(mandatory = True),
            "executable": attr.bool(default = False),
        }),
    },
)
