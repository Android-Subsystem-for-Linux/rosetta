"""Bzlmod extension resolving pure-Python wheels from a workspace uv.lock file offline."""

_HEX_CHARS = "0123456789abcdef"

def _normalize_name(name):
    return name.lower().replace("-", "_").replace(".", "_")

def _strip_comment(line):
    in_str = False
    escaped = False
    for i in range(len(line)):
        ch = line[i]
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == "#":
            return line[:i].strip()
    return line.strip()

def _bracket_delta(text):
    depth = 0
    in_str = False
    escaped = False
    for i in range(len(text)):
        ch = text[i]
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == "[":
            depth += 1
        elif ch == "]":
            depth -= 1
    return depth

def _split_inline_tables(text):
    tables = []
    depth = 0
    start = -1
    in_str = False
    escaped = False
    for i in range(len(text)):
        ch = text[i]
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == "{":
            if depth == 0:
                start = i
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0 and start >= 0:
                tables.append(text[start:i + 1])
                start = -1
    return tables

def _is_ident_char(ch):
    return ch.isalnum() or ch in ("_", "-")

def _extract_quoted_value(text, key):
    key_len = len(key)
    text_len = len(text)
    in_str = False
    escaped = False
    for i in range(text_len):
        ch = text[i]
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
            continue
        if text[i:i + key_len] != key:
            continue
        if i > 0 and _is_ident_char(text[i - 1]):
            continue
        pos = i + key_len

        # Skip whitespace after key, require '=', skip whitespace, then read quoted value.
        eq_pos = -1
        for j in range(pos, text_len):
            c = text[j]
            if c in (" ", "\t"):
                continue
            if c == "=":
                eq_pos = j
            break
        if eq_pos < 0:
            continue
        quote_pos = -1
        for j in range(eq_pos + 1, text_len):
            c = text[j]
            if c in (" ", "\t"):
                continue
            if c == '"':
                quote_pos = j
            break
        if quote_pos < 0:
            continue
        chars = []
        val_escaped = False
        for j in range(quote_pos + 1, text_len):
            c = text[j]
            if val_escaped:
                chars.append(c)
                val_escaped = False
            elif c == "\\":
                val_escaped = True
            elif c == '"':
                return "".join(chars)
            else:
                chars.append(c)
    return ""

def _record_list_tables(list_kind, list_buf, current):
    for tbl in _split_inline_tables(list_buf):
        if list_kind == "dependencies":
            dep = _extract_quoted_value(tbl, "name")
            if dep:
                current["dependencies"].append((_normalize_name(dep), _extract_quoted_value(tbl, "version")))
        elif list_kind == "dev_dependencies":
            dep = _extract_quoted_value(tbl, "name")
            if dep:
                current["dev_dependencies"].append((_normalize_name(dep), _extract_quoted_value(tbl, "version")))
        elif list_kind == "wheels":
            url = _extract_quoted_value(tbl, "url")
            h = _extract_quoted_value(tbl, "hash")
            if url:
                current["wheels"].append((url, h))

def _parse_uv_lock(content, lock_label):
    packages = {}
    by_name = {}
    current = None
    section = ""
    in_list = ""
    list_depth = 0
    list_buf = ""

    def _finish():
        if current != None and current["name"]:
            norm = _normalize_name(current["name"])
            pkg_id = (norm, current["version"])
            if pkg_id in packages:
                fail("{}: duplicate package entry '{}=={}'".format(lock_label, current["name"], current["version"]))
            packages[pkg_id] = current
            if norm not in by_name:
                by_name[norm] = []
            by_name[norm].append(pkg_id)

    for raw_line in content.splitlines():
        line = _strip_comment(raw_line)
        if not line:
            continue
        if in_list:
            list_buf = list_buf + " " + line
            list_depth += _bracket_delta(line)
            if list_depth <= 0:
                _record_list_tables(in_list, list_buf, current)
                in_list = ""
                list_depth = 0
                list_buf = ""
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
            continue
        if current == None:
            continue
        if line.startswith("[") and not line.startswith("[["):
            section = line
            continue

        if section == "package":
            if line.startswith("name =") or line.startswith("name="):
                current["name"] = _extract_quoted_value(line, "name")
            elif line.startswith("version =") or line.startswith("version="):
                current["version"] = _extract_quoted_value(line, "version")
            elif line.startswith("source =") or line.startswith("source="):
                if (
                    _extract_quoted_value(line, "virtual") or
                    _extract_quoted_value(line, "editable") or
                    _extract_quoted_value(line, "directory")
                ):
                    current["virtual"] = True
            elif (line.startswith("dependencies =") or line.startswith("dependencies=")) and "[" in line:
                buf = line[line.find("["):]
                depth = _bracket_delta(buf)
                if depth <= 0:
                    _record_list_tables("dependencies", buf, current)
                else:
                    in_list = "dependencies"
                    list_depth = depth
                    list_buf = buf
            elif (line.startswith("wheels =") or line.startswith("wheels=")) and "[" in line:
                buf = line[line.find("["):]
                depth = _bracket_delta(buf)
                if depth <= 0:
                    _record_list_tables("wheels", buf, current)
                else:
                    in_list = "wheels"
                    list_depth = depth
                    list_buf = buf
        elif section == "[package.dev-dependencies]":
            if "=" in line and "[" in line:
                buf = line[line.find("["):]
                depth = _bracket_delta(buf)
                if depth <= 0:
                    _record_list_tables("dev_dependencies", buf, current)
                else:
                    in_list = "dev_dependencies"
                    list_depth = depth
                    list_buf = buf

    if in_list:
        fail("{}: unterminated list '{}'".format(lock_label, in_list))
    _finish()
    if not packages:
        fail("{}: no [[package]] entries found".format(lock_label))
    return packages, by_name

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

def _resolve_pkg_id(packages, by_name, dep_name, dep_version, lock_label):
    if dep_version:
        pkg_id = (dep_name, dep_version)
        if pkg_id not in packages:
            fail("{}: references missing package '{}=={}'".format(lock_label, dep_name, dep_version))
        return pkg_id
    candidates = by_name.get(dep_name, [])
    if not candidates:
        fail("{}: references missing package '{}'".format(lock_label, dep_name))
    if len(candidates) > 1:
        versions = ", ".join([ver for _, ver in candidates])
        fail("{}: ambiguous unversioned reference to '{}' (versions: {})".format(lock_label, dep_name, versions))
    return candidates[0]

def _collect_closure(packages, by_name, seeds, exclude, lock_label):
    visited = []
    seen = {}
    for s in exclude:
        seen[s] = True
    queue = [_resolve_pkg_id(packages, by_name, dep_name, dep_ver, lock_label) for dep_name, dep_ver in seeds]

    # Starlark has no `while`; bound iterations safely by package count * 8.
    for _ in range(len(packages) * 8 + 16):
        if not queue:
            break
        cur = queue.pop(0)
        if cur in seen:
            continue
        seen[cur] = True
        pkg = packages[cur]
        if not pkg["virtual"]:
            visited.append(cur)
        for dep_name, dep_ver in pkg["dependencies"]:
            nxt = _resolve_pkg_id(packages, by_name, dep_name, dep_ver, lock_label)
            if nxt not in seen:
                queue.append(nxt)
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

    for group_name in sorted(rctx.attr.groups.keys()):
        pkg_names = rctx.attr.groups[group_name]
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}",'.format(group_name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        ":{}",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}_roots",'.format(group_name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        "pkgs/{}/.root",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")

    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)

_uv_wheels_repo = repository_rule(
    implementation = _uv_wheels_repo_impl,
    attrs = {
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
        "groups": attr.string_list_dict(mandatory = True),
    },
)

def _uv_lock_impl(mctx):
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.from_file:
            content = mctx.read(tag.lock)
            lock_label = str(tag.lock)
            packages, by_name = _parse_uv_lock(content, lock_label)

            groups = {}
            all_ids = {}

            for member in tag.members:
                norm_member = _normalize_name(member)
                member_id = _resolve_pkg_id(packages, by_name, norm_member, "", lock_label)
                member_pkg = packages[member_id]
                closure_ids = _collect_closure(
                    packages,
                    by_name,
                    member_pkg["dependencies"],
                    [member_id],
                    lock_label,
                )
                groups[norm_member + "_runtime"] = sorted([k for k, _ in closure_ids])
                for pkg_id in closure_ids:
                    all_ids[pkg_id] = True

            if tag.dev_package:
                dev_key = _normalize_name(tag.dev_package)
                dev_id = _resolve_pkg_id(packages, by_name, dev_key, "", lock_label)
                dev_pkg = packages[dev_id]
                dev_ids = _collect_closure(
                    packages,
                    by_name,
                    dev_pkg["dev_dependencies"],
                    [dev_id],
                    lock_label,
                )
                groups["dev"] = sorted([k for k, _ in dev_ids])
                for pkg_id in dev_ids:
                    all_ids[pkg_id] = True
            else:
                groups["dev"] = []

            urls = {}
            sha256s = {}
            filenames = {}
            selected_versions = {}
            for pkg_id in sorted(all_ids.keys()):
                pkg_key, pkg_ver = pkg_id
                if pkg_key in selected_versions and selected_versions[pkg_key] != pkg_ver:
                    fail("{}: conflicting versions for '{}' in closure: '{}' and '{}'".format(
                        lock_label,
                        pkg_key,
                        selected_versions[pkg_key],
                        pkg_ver,
                    ))
                selected_versions[pkg_key] = pkg_ver
                url, digest, filename = _pick_pure_python_wheel(packages[pkg_id], lock_label)
                urls[pkg_key] = url
                sha256s[pkg_key] = digest
                filenames[pkg_key] = filename

            groups["all"] = sorted(urls.keys())

            _uv_wheels_repo(
                name = tag.name,
                urls = urls,
                sha256s = sha256s,
                filenames = filenames,
                groups = groups,
            )
    return mctx.extension_metadata(reproducible = True)

uv_lock = module_extension(
    implementation = _uv_lock_impl,
    tag_classes = {
        "from_file": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "lock": attr.label(mandatory = True, allow_single_file = True),
            "dev_package": attr.string(default = ""),
            "members": attr.string_list(mandatory = True),
        }),
    },
)
