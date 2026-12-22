"""Pure Starlark uv.lock TOML parser, wheel selector, and dependency closure solver."""

load(":repo_facts.bzl", "validate_sha256")

HOST_PLATFORMS = (
    ("linux_x86_64", "@platforms//os:linux", "@platforms//cpu:x86_64"),
    ("linux_aarch64", "@platforms//os:linux", "@platforms//cpu:aarch64"),
    ("darwin_arm64", "@platforms//os:osx", "@platforms//cpu:aarch64"),
    ("darwin_x86_64", "@platforms//os:osx", "@platforms//cpu:x86_64"),
    ("windows_x86_64", "@platforms//os:windows", "@platforms//cpu:x86_64"),
    ("windows_arm64", "@platforms//os:windows", "@platforms//cpu:arm64"),
)

def normalize_pkg_name(name):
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
                current["dependencies"].append((normalize_pkg_name(dep), _extract_quoted_value(tbl, "version")))
        elif list_kind == "dev_dependencies":
            dep = _extract_quoted_value(tbl, "name")
            if dep:
                if list_group not in current["dev_dependencies"]:
                    current["dev_dependencies"][list_group] = []
                current["dev_dependencies"][list_group].append(
                    (normalize_pkg_name(dep), _extract_quoted_value(tbl, "version")),
                )
        elif list_kind == "wheels":
            url = _extract_quoted_value(tbl, "url")
            h = _extract_quoted_value(tbl, "hash")
            if url:
                current["wheels"].append((url, h))

def _begin_list(kind, group, line, current, state):
    buf = line[line.find("["):]
    depth = _bracket_delta(buf)
    if depth <= 0:
        _record_list_tables(kind, group, buf, current)
    else:
        state["in_list"] = kind
        state["list_group"] = group
        state["list_depth"] = depth
        state["list_buf"] = buf

def _parse_section_line(section, line, current, state):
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
            _begin_list("dependencies", "", line, current, state)
        elif (line.startswith("wheels =") or line.startswith("wheels=")) and "[" in line:
            _begin_list("wheels", "", line, current, state)
    elif section == "[package.dev-dependencies]":
        if "=" in line and "[" in line:
            eq = line.find("=")
            grp = normalize_pkg_name(line[:eq].strip().strip('"'))
            _begin_list("dev_dependencies", grp, line, current, state)

def parse_uv_lock(content, lock_label):
    packages = {}
    by_name = {}
    current = None
    section = ""
    state = {
        "in_list": "",
        "list_group": "",
        "list_depth": 0,
        "list_buf": "",
    }

    def _finish():
        if current != None and current["name"]:
            norm = normalize_pkg_name(current["name"])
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
        if state["in_list"]:
            state["list_buf"] = state["list_buf"] + " " + line
            state["list_depth"] += _bracket_delta(line)
            if state["list_depth"] <= 0:
                _record_list_tables(state["in_list"], state["list_group"], state["list_buf"], current)
                state["in_list"] = ""
                state["list_group"] = ""
                state["list_depth"] = 0
                state["list_buf"] = ""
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
        _parse_section_line(section, line, current, state)

    if state["in_list"]:
        fail("{}: unterminated list '{}'".format(lock_label, state["in_list"]))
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

def try_pick_pure_python_wheel(pkg, lock_label):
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

def try_pick_platform_wheel(pkg, plat_key, python_abi, lock_label):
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

def resolve_pkg_id(packages, by_name, dep_name, dep_version, lock_label):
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

def collect_closure(packages, by_name, seeds, exclude, lock_label):
    visited = []
    seen = {}
    for s in exclude:
        seen[s] = True
    queue = [resolve_pkg_id(packages, by_name, dep_name, dep_ver, lock_label) for dep_name, dep_ver in seeds]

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
            nxt = resolve_pkg_id(packages, by_name, dep_name, dep_ver, lock_label)
            if nxt not in seen:
                queue.append(nxt)
    if queue:
        fail("uv.lock dependency traversal exceeded iteration budget")
    return sorted(visited)
