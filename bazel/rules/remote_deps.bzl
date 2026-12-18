"""Bzlmod extension resolving SHA-256 digests into `MODULE.bazel.lock` facts for remote archives/files."""

load("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive", "http_file")

def _validate_sha256(digest, source_url):
    token = digest.lower()
    if len(token) == 64 and all([c in "0123456789abcdef" for c in token.elems()]):
        return token
    fail("Invalid SHA-256 digest for {}: '{}'".format(source_url, digest))

def _parse_sha256_text(text, source_url):
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        token = [p for p in line.replace("\t", " ").split(" ") if p][0]
        return _validate_sha256(token, source_url)
    fail("Empty SHA-256 file from {}".format(source_url))

def _resolve_all_sha256s(mctx, entries):
    facts = {}
    pending = {}
    idx = 0
    for url, sha256_url in entries:
        if url in facts:
            continue
        cached = mctx.facts.get(url)
        if cached:
            facts[url] = _validate_sha256(cached, url)
            continue
        if url in pending:
            if pending[url][0] != sha256_url:
                fail("Conflicting sha256_url values for {}".format(url))
            continue
        idx += 1
        if sha256_url:
            out = "_sha256_{}.txt".format(idx)
            token = mctx.download(url = sha256_url, output = out, block = False)
            pending[url] = (sha256_url, out, token)
        else:
            out = "_probe_{}".format(idx)
            token = mctx.download(url = url, output = out, block = False)
            pending[url] = ("", out, token)

    for url in sorted(pending.keys()):
        sha256_url, out, token = pending[url]
        res = token.wait()
        if sha256_url:
            digest = _parse_sha256_text(mctx.read(out), sha256_url)
        else:
            digest = _validate_sha256(res.sha256, url)
        facts[url] = digest
    return facts

def _remote_files_repo_impl(rctx):
    manifest_files = {}
    for rel_path in sorted(rctx.attr.urls.keys()):
        url = rctx.attr.urls[rel_path]
        digest = rctx.attr.sha256s[rel_path]
        rctx.download(
            url = url,
            output = rel_path,
            sha256 = digest,
            executable = False,
        )
        manifest_files[rel_path] = digest
    if rctx.attr.manifest_metadata:
        manifest = dict(rctx.attr.manifest_metadata)
        manifest["files"] = manifest_files
        rctx.file("manifest.json", json.encode_indent(manifest, indent = "  ") + "\n", executable = False)
    if rctx.attr.build_file:
        rctx.symlink(rctx.path(rctx.attr.build_file), "BUILD.bazel")
    else:
        exports = sorted(rctx.attr.urls.keys())
        if rctx.attr.manifest_metadata:
            exports.append("manifest.json")
        rctx.file(
            "BUILD.bazel",
            'package(default_visibility = ["//visibility:public"])\nexports_files([\n' +
            "".join(['    "{}",\n'.format(p) for p in exports]) +
            "])\n",
            executable = False,
        )

_remote_files_repo = repository_rule(
    implementation = _remote_files_repo_impl,
    attrs = {
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "build_file": attr.label(),
        "manifest_metadata": attr.string_dict(default = {}),
    },
)

def _remote_deps_impl(mctx):
    archive_tags = []
    file_tags = []
    files_tags = []
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        archive_tags.extend(mod.tags.archive)
        file_tags.extend(mod.tags.file)
        files_tags.extend(mod.tags.files)

    url_entries = [(tag.url, tag.sha256_url) for tag in archive_tags + file_tags]
    for tag in files_tags:
        for url in tag.urls.values():
            url_entries.append((url, ""))

    facts = _resolve_all_sha256s(mctx, url_entries)
    for tag in archive_tags:
        kwargs = {
            "name": tag.name,
            "patch_args": (["-p{}".format(tag.patch_strip)] + list(tag.extra_patch_args)) if tag.patches else [],
            "patches": tag.patches,
            "sha256": facts[tag.url],
            "strip_prefix": tag.strip_prefix,
            "urls": [tag.url],
        }
        if tag.build_file and tag.build_file_content:
            fail("remote_deps.archive '{}': cannot specify both build_file and build_file_content".format(tag.name))
        if tag.build_file_substitutions or (tag.patches and (tag.build_file or tag.build_file_content)):
            if not tag.build_file and not tag.build_file_content:
                fail("remote_deps.archive '{}': build_file_substitutions requires build_file or build_file_content".format(tag.name))
            content = mctx.read(tag.build_file) if tag.build_file else tag.build_file_content
            for placeholder, replacement in sorted(tag.build_file_substitutions.items()):
                if placeholder not in content:
                    fail("remote_deps.archive '{}': placeholder '{}' not found in {}".format(
                        tag.name,
                        placeholder,
                        tag.build_file or "build_file_content",
                    ))
                content = content.replace(placeholder, replacement)
            if tag.patches:
                # Bazel 9's http_archive repo_contents_cache omits patch files from
                # .recorded_inputs; bind each patch's length and Starlark hash into
                # build_file_content so editing any patch deterministically busts the cache.
                fingerprints = []
                for idx, patch in enumerate(tag.patches):
                    patch_text = mctx.read(patch)
                    fingerprints.append("# patch[{}]: len={} hash={}".format(
                        idx,
                        len(patch_text),
                        hash(patch_text),
                    ))
                content = content + "\n" + "\n".join(fingerprints) + "\n"
            kwargs["build_file_content"] = content
        elif tag.build_file:
            kwargs["build_file"] = tag.build_file
        elif tag.build_file_content:
            kwargs["build_file_content"] = tag.build_file_content
        http_archive(**kwargs)
    for tag in file_tags:
        http_file(
            name = tag.name,
            downloaded_file_path = tag.downloaded_file_path,
            executable = tag.executable,
            sha256 = facts[tag.url],
            urls = [tag.url],
        )
    for tag in files_tags:
        urls = dict(tag.urls)
        sha256s = {rel: facts[url] for rel, url in urls.items()}
        kwargs = {
            "name": tag.name,
            "urls": urls,
            "sha256s": sha256s,
            "manifest_metadata": tag.manifest_metadata,
        }
        if tag.build_file:
            kwargs["build_file"] = tag.build_file
        _remote_files_repo(**kwargs)
    return mctx.extension_metadata(reproducible = True, facts = facts)

remote_deps = module_extension(
    implementation = _remote_deps_impl,
    tag_classes = {
        "archive": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "url": attr.string(mandatory = True),
            "sha256_url": attr.string(default = ""),
            "strip_prefix": attr.string(default = ""),
            "build_file": attr.label(),
            "build_file_content": attr.string(default = ""),
            "build_file_substitutions": attr.string_dict(default = {}),
            "patches": attr.label_list(default = []),
            "patch_strip": attr.int(default = 1),
            "extra_patch_args": attr.string_list(default = []),
        }),
        "file": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "url": attr.string(mandatory = True),
            "sha256_url": attr.string(default = ""),
            "downloaded_file_path": attr.string(mandatory = True),
            "executable": attr.bool(default = False),
        }),
        "files": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "urls": attr.string_dict(mandatory = True),
            "build_file": attr.label(),
            "manifest_metadata": attr.string_dict(default = {}),
        }),
    },
)
