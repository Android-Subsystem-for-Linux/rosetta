"""Bzlmod extension to fetch SHA-256 verified Debian `.deb` sysroots and runtime payloads."""

def _deb_repo_impl(rctx):
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("python3 is required to extract pinned Debian .deb archives")

    deb_paths = {}
    for filename, url in rctx.attr.urls.items():
        sha256 = rctx.attr.sha256s[filename]
        dl_path = "_debs/" + filename
        rctx.download(
            url = url,
            output = dl_path,
            sha256 = sha256,
        )
        deb_paths[filename] = str(rctx.path(dl_path))

    spec = {
        "mode": rctx.attr.mode,
        "debs": deb_paths,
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
        fail("deb_sysroot unpack failed for @{}:\n{}\n{}".format(rctx.name, res.stdout, res.stderr))

    rctx.delete("_debs")
    rctx.delete("_unpack_spec.json")
    if rctx.attr.mode == "sysroot":
        rctx.file("sysroot/.rosetta_sysroot", "rosetta-sysroot\n", executable = False)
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
        "build_file_content": attr.string(mandatory = True),
        "_unpack_script": attr.label(default = Label("//bazel/rules:unpack_deb.py")),
    },
)

_SYSROOT_BUILD = """package(default_visibility = ["//visibility:public"])

exports_files(["sysroot/.rosetta_sysroot"])

filegroup(
    name = "sysroot_marker",
    srcs = ["sysroot/.rosetta_sysroot"],
)

filegroup(
    name = "sysroot",
    srcs = glob(["sysroot/**"], allow_empty = False),
)

filegroup(
    name = "cxx_runtime_libs",
    srcs = glob([
        "sysroot/usr/lib/llvm-18/lib/libc++.so.1.0",
        "sysroot/usr/lib/llvm-18/lib/libc++abi.so.1.0",
        "sysroot/usr/lib/llvm-18/lib/libunwind.so.1.0",
    ], allow_empty = True),
)

filegroup(
    name = "cxx_license",
    srcs = glob([
        "sysroot/usr/share/doc/libc++1-18/copyright",
    ], allow_empty = True),
)

filegroup(
    name = "all_files",
    srcs = glob(["**"], exclude = ["BUILD.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]),
)
"""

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

def _resolve_deb_sha256s(mctx, facts, urls, counter):
    sha256s = {}
    for name, url in urls.items():
        digest = facts.get(url) or mctx.facts.get(url)
        if not digest:
            counter[0] += 1
            res = mctx.download(url = url, output = "_deb_probe_{}.deb".format(counter[0]))
            digest = res.sha256
        facts[url] = digest
        sha256s[name] = digest
    return sha256s

def _deb_sysroot_ext_impl(mctx):
    facts = {}
    counter = [0]
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.sysroot:
            urls = dict(tag.urls)
            sha256s = _resolve_deb_sha256s(mctx, facts, urls, counter)
            _deb_repo(
                name = tag.name,
                mode = "sysroot",
                urls = urls,
                sha256s = sha256s,
                out_subdir = "sysroot",
                extra_symlinks = tag.extra_symlinks,
                build_file_content = _SYSROOT_BUILD,
            )
        for tag in mod.tags.members:
            urls = dict(tag.urls)
            sha256s = _resolve_deb_sha256s(mctx, facts, urls, counter)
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

deb_sysroot = module_extension(
    implementation = _deb_sysroot_ext_impl,
    tag_classes = {
        "sysroot": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "urls": attr.string_dict(mandatory = True),
            "extra_symlinks": attr.string_dict(),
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
