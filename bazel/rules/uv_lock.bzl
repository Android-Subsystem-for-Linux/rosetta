"""Bzlmod extension resolving workspace uv.lock wheels offline for cosmo-python (pure) and host CPython (native)."""

load(":repo_facts.bzl", "validate_sha256")

_HOST_PLATFORMS = (
    ("linux_x86_64", "@platforms//os:linux", "@platforms//cpu:x86_64"),
    ("linux_aarch64", "@platforms//os:linux", "@platforms//cpu:aarch64"),
    ("darwin_arm64", "@platforms//os:osx", "@platforms//cpu:aarch64"),
    ("darwin_x86_64", "@platforms//os:osx", "@platforms//cpu:x86_64"),
    ("windows_x86_64", "@platforms//os:windows", "@platforms//cpu:x86_64"),
    ("windows_arm64", "@platforms//os:windows", "@platforms//cpu:arm64"),
)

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

def _record_list_tables(list_kind, list_group, list_buf, current):
    for tbl in _split_inline_tables(list_buf):
        if list_kind == "dependencies":
            dep = _extract_quoted_value(tbl, "name")
            if dep:
                current["dependencies"].append((_normalize_name(dep), _extract_quoted_value(tbl, "version")))
        elif list_kind == "dev_dependencies":
            dep = _extract_quoted_value(tbl, "name")
            if dep:
                if list_group not in current["dev_dependencies"]:
                    current["dev_dependencies"][list_group] = []
                current["dev_dependencies"][list_group].append(
                    (_normalize_name(dep), _extract_quoted_value(tbl, "version")),
                )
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
    list_group = ""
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
                _record_list_tables(in_list, list_group, list_buf, current)
                in_list = ""
                list_group = ""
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
                "dev_dependencies": {},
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
                    _record_list_tables("dependencies", "", buf, current)
                else:
                    in_list = "dependencies"
                    list_depth = depth
                    list_buf = buf
            elif (line.startswith("wheels =") or line.startswith("wheels=")) and "[" in line:
                buf = line[line.find("["):]
                depth = _bracket_delta(buf)
                if depth <= 0:
                    _record_list_tables("wheels", "", buf, current)
                else:
                    in_list = "wheels"
                    list_depth = depth
                    list_buf = buf
        elif section == "[package.dev-dependencies]":
            if "=" in line and "[" in line:
                eq = line.find("=")
                grp = _normalize_name(line[:eq].strip().strip('"'))
                buf = line[line.find("["):]
                depth = _bracket_delta(buf)
                if depth <= 0:
                    _record_list_tables("dev_dependencies", grp, buf, current)
                else:
                    in_list = "dev_dependencies"
                    list_group = grp
                    list_depth = depth
                    list_buf = buf

    if in_list:
        fail("{}: unterminated list '{}'".format(lock_label, in_list))
    _finish()
    if not packages:
        fail("{}: no [[package]] entries found".format(lock_label))
    return packages, by_name

def _validate_wheel(url, h, pkg_name, lock_label):
    if not h.startswith("sha256:"):
        fail("{}: package '{}' wheel {} missing sha256 hash".format(lock_label, pkg_name, url))
    digest = validate_sha256(h[len("sha256:"):], "{}: package '{}'".format(lock_label, pkg_name))
    filename = url.rsplit("/", 1)[-1]
    return (url, digest, filename)

def _try_pick_pure_python_wheel(pkg, lock_label):
    for url, h in pkg["wheels"]:
        if url.endswith("-py3-none-any.whl") or url.endswith("-py2.py3-none-any.whl"):
            return _validate_wheel(url, h, pkg["name"], lock_label)
    return None

def _abi_rank(filename, python_abi):
    """Returns 2 for exact CPython ABI match, 1 for compatible abi3 match, 0 otherwise."""
    if "-{abi}-{abi}-".format(abi = python_abi) in filename:
        return 2
    if "-abi3-" in filename and "-cp3" in filename:
        return 1
    return 0

def _platform_matches(filename, plat_key):
    if not filename.endswith(".whl"):
        return False
    stem = filename[:-4]
    parts = stem.split("-")
    if len(parts) < 5:
        return False
    plat_tag = parts[-1]
    if plat_key == "linux_x86_64":
        return "manylinux" in plat_tag and plat_tag.endswith("x86_64") and "musllinux" not in plat_tag
    if plat_key == "linux_aarch64":
        return "manylinux" in plat_tag and plat_tag.endswith("aarch64") and "musllinux" not in plat_tag
    if plat_key == "darwin_arm64":
        return "macosx_" in plat_tag and (plat_tag.endswith("_arm64") or plat_tag.endswith("_universal2"))
    if plat_key == "darwin_x86_64":
        return "macosx_" in plat_tag and (plat_tag.endswith("_x86_64") or plat_tag.endswith("_universal2"))
    if plat_key == "windows_x86_64":
        return plat_tag == "win_amd64"
    if plat_key == "windows_arm64":
        return plat_tag == "win_arm64"
    return False

def _try_pick_platform_wheel(pkg, plat_key, python_abi, lock_label):
    best_score = -1
    best_entry = None
    for url, h in pkg["wheels"]:
        filename = url.rsplit("/", 1)[-1]
        abi_score = _abi_rank(filename, python_abi)
        if abi_score == 0 or not _platform_matches(filename, plat_key):
            continue

        # Prefer arch-specific macOS wheel over universal2, and exact cp3xx over abi3.
        specific_bonus = 0 if "_universal2" in filename else 1
        score = abi_score * 10 + specific_bonus
        if score > best_score:
            best_score = score
            best_entry = (url, h)
    if best_entry == None:
        return None
    return _validate_wheel(best_entry[0], best_entry[1], pkg["name"], lock_label)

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

def _extract_wheels_to_repo(rctx, urls, sha256s, filenames):
    build_lines = [
        'package(default_visibility = ["//visibility:public"])',
        "",
    ]
    for norm_name in sorted(urls.keys()):
        url = urls[norm_name]
        sha256 = sha256s[norm_name]
        filename = filenames[norm_name]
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
            "filegroup(",
            '    name = "{}_root",'.format(norm_name),
            '    srcs = ["{}/.root"],'.format(pkg_dir),
            ")",
            "",
        ])
    rctx.delete("_wheels")
    return build_lines

def _uv_platform_wheels_repo_impl(rctx):
    build_lines = _extract_wheels_to_repo(rctx, rctx.attr.urls, rctx.attr.sha256s, rctx.attr.filenames)
    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)

_uv_platform_wheels_repo = repository_rule(
    implementation = _uv_platform_wheels_repo_impl,
    attrs = {
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
    },
)

def _uv_wheels_repo_impl(rctx):
    build_lines = _extract_wheels_to_repo(rctx, rctx.attr.urls, rctx.attr.sha256s, rctx.attr.filenames)

    platform_pkgs = rctx.attr.platform_packages
    if platform_pkgs:
        for plat_key, os_c, cpu_c in _HOST_PLATFORMS:
            build_lines.extend([
                "config_setting(",
                '    name = "_plat_{}",'.format(plat_key),
                "    constraint_values = [",
                '        "{}",'.format(os_c),
                '        "{}",'.format(cpu_c),
                "    ],",
                ")",
                "",
            ])

        for pkg_name in sorted(platform_pkgs):
            build_lines.extend([
                "filegroup(",
                '    name = "{}",'.format(pkg_name),
                "    srcs = select({",
            ])
            for plat_key, _, _ in _HOST_PLATFORMS:
                build_lines.append(
                    '        ":_plat_{plat}": ["@{repo}_{plat}//:{pkg}"],'.format(
                        plat = plat_key,
                        repo = rctx.attr.hub_name,
                        pkg = pkg_name,
                    ),
                )
            build_lines.extend([
                "    }),",
                ")",
                "",
                "filegroup(",
                '    name = "{}_root",'.format(pkg_name),
                "    srcs = select({",
            ])
            for plat_key, _, _ in _HOST_PLATFORMS:
                build_lines.append(
                    '        ":_plat_{plat}": ["@{repo}_{plat}//:{pkg}_root"],'.format(
                        plat = plat_key,
                        repo = rctx.attr.hub_name,
                        pkg = pkg_name,
                    ),
                )
            build_lines.extend([
                "    }),",
                ")",
                "",
            ])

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
            build_lines.append('        ":{}_root",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")

    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)

_uv_wheels_repo = repository_rule(
    implementation = _uv_wheels_repo_impl,
    attrs = {
        "hub_name": attr.string(mandatory = True),
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
        "platform_packages": attr.string_list(default = []),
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

            pure_members = {_normalize_name(m): True for m in tag.pure_python_members}
            pure_dev_groups = {_normalize_name(g): True for g in tag.pure_python_dev_groups}

            groups = {}
            all_ids = {}
            must_be_pure = {}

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
                    if norm_member in pure_members:
                        must_be_pure[pkg_id[0]] = True

            if tag.dev_package:
                dev_key = _normalize_name(tag.dev_package)
                dev_id = _resolve_pkg_id(packages, by_name, dev_key, "", lock_label)
                dev_pkg = packages[dev_id]
                all_dev_ids = {}
                for grp_name in sorted(dev_pkg["dev_dependencies"].keys()):
                    grp_ids = _collect_closure(
                        packages,
                        by_name,
                        dev_pkg["dev_dependencies"][grp_name],
                        [dev_id],
                        lock_label,
                    )
                    target_name = "dev" if grp_name == "dev" else "dev_" + grp_name
                    groups[target_name] = sorted([k for k, _ in grp_ids])
                    for pkg_id in grp_ids:
                        all_ids[pkg_id] = True
                        all_dev_ids[pkg_id] = True
                        if grp_name in pure_dev_groups:
                            must_be_pure[pkg_id[0]] = True
                if "dev" not in groups:
                    groups["dev"] = sorted([k for k, _ in all_dev_ids.keys()])
            else:
                groups["dev"] = []

            pure_urls = {}
            pure_sha256s = {}
            pure_filenames = {}
            plat_urls = {plat_key: {} for plat_key, _, _ in _HOST_PLATFORMS}
            plat_sha256s = {plat_key: {} for plat_key, _, _ in _HOST_PLATFORMS}
            plat_filenames = {plat_key: {} for plat_key, _, _ in _HOST_PLATFORMS}
            platform_packages = []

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
                pkg = packages[pkg_id]
                pure_whl = _try_pick_pure_python_wheel(pkg, lock_label)

                if pkg_key in must_be_pure:
                    if pure_whl == None:
                        fail("{}: cosmo-python package '{}' has no pure-Python py3-none-any.whl wheel".format(
                            lock_label,
                            pkg["name"],
                        ))
                    pure_urls[pkg_key], pure_sha256s[pkg_key], pure_filenames[pkg_key] = pure_whl
                    continue

                # Host-only package: prefer compiled platform wheel matching python_abi when available
                # (required for C extensions such as librt/ast-serialize, and accelerates mypyc mypy).
                has_native = False
                per_plat = {}
                if tag.python_abi:
                    for plat_key, _, _ in _HOST_PLATFORMS:
                        native_whl = _try_pick_platform_wheel(pkg, plat_key, tag.python_abi, lock_label)
                        if native_whl != None:
                            has_native = True
                            per_plat[plat_key] = native_whl
                        elif pure_whl != None:
                            per_plat[plat_key] = pure_whl
                if has_native:
                    missing = [p for p, _, _ in _HOST_PLATFORMS if p not in per_plat]
                    if missing:
                        fail("{}: host package '{}' lacks {} wheels for platforms: {}".format(
                            lock_label,
                            pkg["name"],
                            tag.python_abi,
                            ", ".join(missing),
                        ))
                    platform_packages.append(pkg_key)
                    for plat_key, whl in per_plat.items():
                        plat_urls[plat_key][pkg_key], plat_sha256s[plat_key][pkg_key], plat_filenames[plat_key][pkg_key] = whl
                elif pure_whl != None:
                    pure_urls[pkg_key], pure_sha256s[pkg_key], pure_filenames[pkg_key] = pure_whl
                else:
                    fail("{}: package '{}' has neither pure-Python nor {} platform wheels".format(
                        lock_label,
                        pkg["name"],
                        tag.python_abi,
                    ))

            groups["all"] = sorted(list(pure_urls.keys()) + platform_packages)

            for plat_key, _, _ in _HOST_PLATFORMS:
                if platform_packages:
                    _uv_platform_wheels_repo(
                        name = "{}_{}".format(tag.name, plat_key),
                        urls = plat_urls[plat_key],
                        sha256s = plat_sha256s[plat_key],
                        filenames = plat_filenames[plat_key],
                    )

            _uv_wheels_repo(
                name = tag.name,
                hub_name = tag.name,
                urls = pure_urls,
                sha256s = pure_sha256s,
                filenames = pure_filenames,
                platform_packages = sorted(platform_packages),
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
            "pure_python_members": attr.string_list(default = []),
            "pure_python_dev_groups": attr.string_list(default = []),
            "python_abi": attr.string(default = ""),
        }),
    },
)
