"""Bzlmod extension to fetch SHA-256 verified Debian `.deb` cross-compilation sysroots and extracted payloads."""

_DATA_TAR_FORMATS = (
    ("data.tar.xz", "xz"),
    ("data.tar.zst", "zst"),
    ("data.tar.gz", "gz"),
    ("data.tar.bz2", "bz2"),
    ("data.tar", ""),
)

_RESERVED_SYSROOT_TARGETS = ("sysroot", "sysroot_marker", "all_files")

def _extract_deb_data_tar(rctx, filename, url, sha256):
    # Unpack `.deb` (`ar`) and decompress `data.tar.*` via Bazel's built-in JVM extractors so
    # repository fetching never depends on host `ar`/`xz` or Python's optional `_lzma` extension.
    ar_dir = "_debs/" + filename
    rctx.download_and_extract(
        url = url,
        sha256 = sha256,
        output = ar_dir,
        type = "deb",
    )
    ar_root = rctx.path(ar_dir)
    for member_name, comp_type in _DATA_TAR_FORMATS:
        payload = ar_root.get_child(member_name)
        if not payload.exists:
            continue
        if not comp_type:
            return str(payload)
        tar_dir = "_tars/" + filename
        rctx.extract(
            archive = payload,
            output = tar_dir,
            type = comp_type,
        )
        entries = rctx.path(tar_dir).readdir()
        if len(entries) != 1:
            fail("{}: expected single decompressed tar in {}, got {}".format(filename, tar_dir, entries))
        return str(entries[0])
    fail("{}: missing supported data.tar* payload in .deb archive".format(filename))

def _deb_repo_impl(rctx):
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("python3 is required to extract pinned Debian .deb archives")

    deb_tars = {}
    for filename, url in rctx.attr.urls.items():
        deb_tars[filename] = _extract_deb_data_tar(
            rctx,
            filename,
            url,
            rctx.attr.sha256s[filename],
        )

    spec = {
        "mode": rctx.attr.mode,
        "tars": deb_tars,
        "out_dir": str(rctx.path(rctx.attr.out_subdir)),
        "members": dict(rctx.attr.members),
        "executable_prefixes": list(rctx.attr.executable_prefixes),
        "write_sha256sums": rctx.attr.write_sha256sums,
        "extra_symlinks": dict(rctx.attr.extra_symlinks),
    }
    rctx.file("_unpack_spec.json", json.encode(spec), executable = False)

    script_path = rctx.path(rctx.attr._unpack_script)
    rctx.watch(script_path)
    res = rctx.execute([python, str(script_path), str(rctx.path("_unpack_spec.json"))])
    if res.return_code != 0:
        fail("deb_packages unpack failed for @{}:\n{}\n{}".format(rctx.name, res.stdout, res.stderr))

    rctx.delete("_debs")
    rctx.delete("_tars")
    rctx.delete("_unpack_spec.json")
    if rctx.attr.mode == "sysroot":
        rctx.file("sysroot/.sysroot", "sysroot\n", executable = False)
    rctx.file("BUILD.bazel", rctx.attr.build_file_content, executable = False)

_deb_repo = repository_rule(
    implementation = _deb_repo_impl,
    attrs = {
        "mode": attr.string(mandatory = True, values = ["sysroot", "members"]),
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "members": attr.string_dict(),
        "out_subdir": attr.string(default = "."),
        "executable_prefixes": attr.string_list(),
        "write_sha256sums": attr.bool(default = False),
        "extra_symlinks": attr.string_dict(),
        "build_file_content": attr.string(default = ""),
        "_unpack_script": attr.label(default = Label("//bazel/rules:unpack_deb.py")),
    },
)

def _sysroot_build(filegroups):
    lines = [
        'package(default_visibility = ["//visibility:public"])',
        "",
        'exports_files(["sysroot/.sysroot"])',
        "",
        "filegroup(",
        '    name = "sysroot_marker",',
        '    srcs = ["sysroot/.sysroot"],',
        ")",
        "",
        "filegroup(",
        '    name = "sysroot",',
        '    srcs = glob(["sysroot/**"], allow_empty = False),',
        ")",
        "",
    ]
    for name in sorted(filegroups):
        if name in _RESERVED_SYSROOT_TARGETS:
            fail("deb_packages.sysroot filegroup '{}' collides with reserved target".format(name))
        paths = filegroups[name]
        if not paths:
            fail("deb_packages.sysroot filegroup '{}' must list at least one file".format(name))
        lines.append("filegroup(")
        lines.append('    name = "{}",'.format(name))
        lines.append("    srcs = [")
        for rel in paths:
            if not rel or rel.startswith("/") or ".." in rel.split("/"):
                fail("deb_packages.sysroot filegroup '{}' has invalid path '{}'".format(name, rel))
            lines.append('        "sysroot/{}",'.format(rel))
        lines.append("    ],")
        lines.append(")")
        lines.append("")
    lines.extend([
        "filegroup(",
        '    name = "all_files",',
        '    srcs = glob(["**"], exclude = ["BUILD.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]),',
        ")",
        "",
    ])
    return "\n".join(lines)

def _members_build(exports):
    lines = [
        'package(default_visibility = ["//visibility:public"])',
        "",
        "exports_files([",
    ]
    for path in sorted(exports):
        lines.append('    "{}",'.format(path))
    lines.extend([
        "])",
        "",
        "filegroup(",
        '    name = "files",',
        '    srcs = glob(["**"], exclude = ["BUILD.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]),',
        ")",
        "",
    ])
    return "\n".join(lines)

def _validate_sha256(digest, url):
    token = digest.lower()
    if len(token) == 64 and all([c in "0123456789abcdef" for c in token.elems()]):
        return token
    fail("Invalid SHA-256 digest for {}: '{}'".format(url, digest))

def _resolve_all_deb_sha256s(mctx, url_dicts):
    facts = {}
    pending = {}
    idx = 0
    for urls in url_dicts:
        for url in urls.values():
            if url in facts or url in pending:
                continue
            cached = mctx.facts.get(url)
            if cached:
                facts[url] = _validate_sha256(cached, url)
            else:
                idx += 1
                pending[url] = mctx.download(
                    url = url,
                    output = "_deb_probe_{}.deb".format(idx),
                    block = False,
                )
    for url in sorted(pending.keys()):
        res = pending[url].wait()
        facts[url] = _validate_sha256(res.sha256, url)
    return facts

def _deb_packages_ext_impl(mctx):
    sysroot_tags = []
    members_tags = []
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        sysroot_tags.extend(mod.tags.sysroot)
        members_tags.extend(mod.tags.members)

    facts = _resolve_all_deb_sha256s(
        mctx,
        [tag.urls for tag in sysroot_tags] + [tag.urls for tag in members_tags],
    )
    for tag in sysroot_tags:
        urls = dict(tag.urls)
        sha256s = {name: facts[url] for name, url in urls.items()}
        _deb_repo(
            name = tag.name,
            mode = "sysroot",
            urls = urls,
            sha256s = sha256s,
            out_subdir = "sysroot",
            extra_symlinks = tag.extra_symlinks,
            build_file_content = _sysroot_build(tag.filegroups),
        )
    for tag in members_tags:
        urls = dict(tag.urls)
        sha256s = {name: facts[url] for name, url in urls.items()}
        exports = list(tag.members.values())
        if tag.write_sha256sums:
            exports.append("SHA256SUMS")
        _deb_repo(
            name = tag.name,
            mode = "members",
            urls = urls,
            sha256s = sha256s,
            members = tag.members,
            out_subdir = ".",
            executable_prefixes = tag.executable_prefixes,
            write_sha256sums = tag.write_sha256sums,
            build_file_content = _members_build(exports),
        )
    return mctx.extension_metadata(reproducible = True, facts = facts)

deb_packages = module_extension(
    implementation = _deb_packages_ext_impl,
    tag_classes = {
        "sysroot": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "urls": attr.string_dict(mandatory = True),
            "extra_symlinks": attr.string_dict(),
            "filegroups": attr.string_list_dict(),
        }),
        "members": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "urls": attr.string_dict(mandatory = True),
            "members": attr.string_dict(mandatory = True),
            "executable_prefixes": attr.string_list(),
            "write_sha256sums": attr.bool(default = False),
        }),
    },
)
