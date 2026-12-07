"""Bzlmod extension resolving pure-Python wheels from a uv.lock file offline."""

_HEX_CHARS = "0123456789abcdef"


def _normalize_name(name):
    return name.lower().replace("-", "_").replace(".", "_")


def _extract_quoted_value(text, key):
    for needle in (key + ' = "', key + '="'):
        idx = text.find(needle)
        if idx >= 0:
            start = idx + len(needle)
            end = text.find('"', start)
            if end > start:
                return text[start:end]
    return ""


def _parse_uv_lock(content, lock_label):
    packages = {}
    current = None
    section = ""
    in_list = ""

    def _finish():
        if current != None and current["name"]:
            packages[_normalize_name(current["name"])] = current

    for raw_line in content.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[package]]":
            _finish()
            current = {
                "name": "",
                "version": "",
                "virtual": False,
                "dependencies": [],
                "dev_dependencies": [],
                "wheels": [],
            }
            section = "package"
            in_list = ""
            continue
        if current == None:
            continue
        if line.startswith("[") and not line.startswith("[["):
            section = line
            in_list = ""
            continue

        if section == "package":
            if in_list == "":
                if line.startswith("name ="):
                    current["name"] = _extract_quoted_value(line, "name")
                elif line.startswith("version ="):
                    current["version"] = _extract_quoted_value(line, "version")
                elif line.startswith("source ="):
                    if "virtual =" in line or "editable =" in line:
                        current["virtual"] = True
                elif line.startswith("dependencies = ["):
                    dep = _extract_quoted_value(line, "name")
                    if dep:
                        current["dependencies"].append(_normalize_name(dep))
                    if not line.endswith("]"):
                        in_list = "dependencies"
                elif line.startswith("wheels = ["):
                    url = _extract_quoted_value(line, "url")
                    h = _extract_quoted_value(line, "hash")
                    if url:
                        current["wheels"].append((url, h))
                    if not line.endswith("]"):
                        in_list = "wheels"
            elif in_list == "dependencies":
                dep = _extract_quoted_value(line, "name")
                if dep:
                    current["dependencies"].append(_normalize_name(dep))
                if line == "]" or line.endswith("]"):
                    in_list = ""
            elif in_list == "wheels":
                url = _extract_quoted_value(line, "url")
                h = _extract_quoted_value(line, "hash")
                if url:
                    current["wheels"].append((url, h))
                if line == "]" or line.endswith("]"):
                    in_list = ""
        elif section == "[package.dev-dependencies]":
            if in_list == "":
                if "= [" in line:
                    dep = _extract_quoted_value(line, "name")
                    if dep:
                        current["dev_dependencies"].append(_normalize_name(dep))
                    if not line.endswith("]"):
                        in_list = "dev_dependencies"
            elif in_list == "dev_dependencies":
                dep = _extract_quoted_value(line, "name")
                if dep:
                    current["dev_dependencies"].append(_normalize_name(dep))
                if line == "]" or line.endswith("]"):
                    in_list = ""

    _finish()
    if not packages:
        fail("{}: no [[package]] entries found".format(lock_label))
    return packages


def _pick_pure_python_wheel(pkg, lock_label):
    for url, h in pkg["wheels"]:
        if not (url.endswith("-py3-none-any.whl") or url.endswith("-py2.py3-none-any.whl")):
            continue
        if not h.startswith("sha256:"):
            fail("{}: package '{}' wheel {} missing sha256 hash".format(lock_label, pkg["name"], url))
        digest = h[len("sha256:"):].lower()
        if len(digest) != 64 or not all([c in _HEX_CHARS for c in digest.elems()]):
            fail("{}: package '{}' has invalid sha256 '{}'".format(lock_label, pkg["name"], h))
        filename = url.rsplit("/", 1)[-1]
        return (url, digest, filename)
    fail("{}: package '{}' has no pure-Python py3-none-any.whl wheel".format(lock_label, pkg["name"]))


def _collect_closure(packages, seeds, exclude):
    visited = []
    seen = {}
    for s in exclude:
        seen[s] = True
    queue = list(seeds)
    # Starlark has no `while`; bound iterations safely by package count * 8.
    for _ in range(len(packages) * 8 + 16):
        if not queue:
            break
        cur = queue.pop(0)
        if cur in seen:
            continue
        if cur not in packages:
            fail("uv.lock references missing package '{}'".format(cur))
        seen[cur] = True
        pkg = packages[cur]
        if not pkg["virtual"]:
            visited.append(cur)
        for dep in pkg["dependencies"]:
            if dep not in seen:
                queue.append(dep)
    if queue:
        fail("uv.lock dependency traversal exceeded iteration budget")
    return sorted(visited)


def _uv_wheels_repo_impl(rctx):
    build_lines = [
        'package(default_visibility = ["//visibility:public"])',
        "",
    ]
    for norm_name in sorted(rctx.attr.urls.keys()):
        url = rctx.attr.urls[norm_name]
        sha256 = rctx.attr.sha256s[norm_name]
        filename = rctx.attr.filenames[norm_name]
        whl_rel = "_wheels/" + filename
        pkg_dir = "pkgs/" + norm_name
        rctx.download(
            url = url,
            sha256 = sha256,
            output = whl_rel,
        )
        rctx.extract(
            archive = whl_rel,
            output = pkg_dir,
            type = "zip",
        )
        rctx.delete(whl_rel)
        rctx.file(pkg_dir + "/.root", norm_name + "\n", executable = False)
        build_lines.extend([
            "filegroup(",
            '    name = "{}",'.format(norm_name),
            '    srcs = glob(["{}/**"], exclude_directories = 1),'.format(pkg_dir),
            ")",
            "",
        ])

    rctx.delete("_wheels")

    def _emit_group(name, pkg_names):
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}",'.format(name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        ":{}",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}_roots",'.format(name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        "pkgs/{}/.root",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")

    _emit_group("runtime", rctx.attr.runtime)
    _emit_group("dev", rctx.attr.dev)
    _emit_group("all", sorted(rctx.attr.runtime + rctx.attr.dev))
    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)


_uv_wheels_repo = repository_rule(
    implementation = _uv_wheels_repo_impl,
    attrs = {
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
        "runtime": attr.string_list(mandatory = True),
        "dev": attr.string_list(mandatory = True),
    },
)


def _uv_lock_impl(mctx):
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.from_file:
            content = mctx.read(tag.lock)
            packages = _parse_uv_lock(content, str(tag.lock))
            root_key = _normalize_name(tag.root_package)
            if root_key not in packages:
                fail("{}: root package '{}' not found".format(tag.lock, tag.root_package))
            root_pkg = packages[root_key]
            runtime_pkgs = _collect_closure(packages, root_pkg["dependencies"], [root_key])
            dev_pkgs = _collect_closure(
                packages,
                root_pkg["dev_dependencies"],
                [root_key] + runtime_pkgs,
            )

            urls = {}
            sha256s = {}
            filenames = {}
            for pkg_key in runtime_pkgs + dev_pkgs:
                url, digest, filename = _pick_pure_python_wheel(packages[pkg_key], str(tag.lock))
                urls[pkg_key] = url
                sha256s[pkg_key] = digest
                filenames[pkg_key] = filename

            _uv_wheels_repo(
                name = tag.name,
                urls = urls,
                sha256s = sha256s,
                filenames = filenames,
                runtime = runtime_pkgs,
                dev = dev_pkgs,
            )
    return mctx.extension_metadata(reproducible = True)


uv_lock = module_extension(
    implementation = _uv_lock_impl,
    tag_classes = {
        "from_file": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "lock": attr.label(mandatory = True, allow_single_file = True),
            "root_package": attr.string(mandatory = True),
        }),
    },
)
