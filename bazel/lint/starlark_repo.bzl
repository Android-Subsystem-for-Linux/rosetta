"""Bzlmod extension exposing workspace Starlark files, layout inventory, and Kotlin analysis targets."""

def _is_starlark_file(name, exact_names, suffixes):
    if name in exact_names:
        return True
    for sfx in suffixes:
        if name.endswith(sfx):
            return True
    return False

def _load_bazelignore(content, skip_dirs, skip_rel_dirs):
    for raw in content.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        entry = line.rstrip("/")
        if not entry or entry.startswith("."):
            continue
        if "/" in entry:
            skip_rel_dirs[entry] = True
        else:
            skip_dirs[entry] = True

def _is_ident_char(ch):
    return ("a" <= ch and ch <= "z") or ("A" <= ch and ch <= "Z") or ("0" <= ch and ch <= "9") or ch == "_"

def _extract_string_literal(text, pos):
    quote = text[pos]
    n = len(text)
    if text[pos:pos + 3] == quote * 3:
        delim = quote * 3
        i = pos + 3
        buf = []
        for _ in range(n):
            if i >= n:
                return None, n
            if text[i] == "\\" and i + 1 < n:
                buf.append(text[i + 1])
                i += 2
                continue
            if text[i:i + 3] == delim:
                return "".join(buf), i + 3
            buf.append(text[i])
            i += 1
        return None, n

    i = pos + 1
    buf = []
    for _ in range(n):
        if i >= n:
            return None, n
        ch = text[i]
        if ch == "\\" and i + 1 < n:
            buf.append(text[i + 1])
            i += 2
            continue
        if ch == quote:
            return "".join(buf), i + 1
        buf.append(ch)
        i += 1
    return None, n

def _find_call_name_kw(text, open_paren_idx):
    """Returns the literal string value of top-level `name = "..."` inside a call, or None."""
    depth = 1
    i = open_paren_idx + 1
    n = len(text)
    for _ in range(n):
        if i >= n or depth == 0:
            break
        ch = text[i]
        if ch == "#":
            nl = text.find("\n", i)
            i = n if nl == -1 else nl + 1
            continue
        if ch in ('"', "'"):
            _, i = _extract_string_literal(text, i)
            continue
        if ch in ("(", "[", "{"):
            depth += 1
            i += 1
            continue
        if ch in (")", "]", "}"):
            depth -= 1
            i += 1
            continue
        if depth == 1 and ch == "n" and text[i:i + 4] == "name":
            prev_ok = i == 0 or not _is_ident_char(text[i - 1])
            after = i + 4
            next_ok = after >= n or not _is_ident_char(text[after])
            if prev_ok and next_ok:
                j = after
                for _ in range(n):
                    if j >= n or text[j] not in (" ", "\t", "\r", "\n"):
                        break
                    j += 1
                if j < n and text[j] == "=" and (j + 1 >= n or text[j + 1] != "="):
                    j += 1
                    for _ in range(n):
                        if j >= n or text[j] not in (" ", "\t", "\r", "\n"):
                            break
                        j += 1
                    if j < n and text[j] in ('"', "'"):
                        val, _ = _extract_string_literal(text, j)
                        return val
        i += 1
    return None

def _collect_kotlin_analysis_targets(pkg, text, out_targets):
    """Discovers top-level `kotlin_analysis_target` and `kt_android_module` targets in a BUILD.bazel file."""
    prefixes = (
        ("kotlin_analysis_target", ""),
        ("kt_android_module", "_kotlin_analysis"),
    )
    i = 0
    n = len(text)
    depth = 0
    at_line_start = True
    for _ in range(n):
        if i >= n:
            break
        ch = text[i]
        if ch == "#":
            nl = text.find("\n", i)
            i = n if nl == -1 else nl + 1
            at_line_start = True
            continue
        if ch in ('"', "'"):
            _, i = _extract_string_literal(text, i)
            at_line_start = False
            continue
        if ch == "\n":
            i += 1
            at_line_start = True
            continue
        if ch in ("(", "[", "{"):
            depth += 1
            i += 1
            at_line_start = False
            continue
        if ch in (")", "]", "}"):
            depth = depth - 1 if depth > 0 else 0
            i += 1
            at_line_start = False
            continue
        if depth == 0 and at_line_start:
            matched = False
            for rule_name, suffix in prefixes:
                if text[i:i + len(rule_name)] == rule_name:
                    j = i + len(rule_name)
                    for _ in range(n):
                        if j >= n or text[j] not in (" ", "\t"):
                            break
                        j += 1
                    if j < n and text[j] == "(":
                        target_name = _find_call_name_kw(text, j)
                        if target_name:
                            out_targets.append("//{}:{}{}".format(pkg, target_name, suffix))
                        i = j
                        at_line_start = False
                        matched = True
                        break
            if matched:
                continue
        if ch not in (" ", "\t"):
            at_line_start = False
        i += 1

def _should_stage_extra(rel, name, exact_set, prefixes, suffixes):
    if rel in exact_set:
        return True
    if not any([name.endswith(sfx) for sfx in suffixes]):
        return False
    return any([rel.startswith(p) for p in prefixes])

def _add_ancestors(rel_path, dir_set, include_self = False):
    parts = rel_path.split("/")
    limit = len(parts) if include_self else len(parts) - 1
    acc = ""
    for i in range(limit):
        acc = (acc + "/" + parts[i]) if acc else parts[i]
        dir_set[acc] = True

def _record_symlink_target(entry, rel, ws_real_prefix, symlink_targets):
    if not entry.exists:
        symlink_targets[rel] = ""
        return
    resolved = str(entry.realpath)
    if resolved.startswith(ws_real_prefix):
        symlink_targets[rel] = resolved[len(ws_real_prefix):]
    else:
        symlink_targets[rel] = resolved

def _starlark_repo_impl(rctx):
    cfg = json.decode(rctx.read(rctx.attr._walk_config))
    skip_dirs = {d: True for d in cfg["skip_dirs"]}
    skip_rel_dirs = {d: True for d in cfg.get("skip_rel_dirs", [])}
    _load_bazelignore(rctx.read(rctx.attr._bazelignore), skip_dirs, skip_rel_dirs)
    shallow_dirs = {d: True for d in cfg.get("shallow_dirs", [])}
    skip_files = {f: True for f in cfg.get("skip_files", [])}
    skip_file_suffixes = tuple(cfg.get("skip_file_suffixes", []))
    exact_names = {n: True for n in cfg["starlark_exact_names"]}
    suffixes = tuple(cfg["starlark_suffixes"])
    extra_exact = {p: True for p in cfg.get("extra_stage_exact", [])}
    extra_prefixes = tuple(cfg.get("extra_stage_prefixes", []))
    extra_suffixes = tuple(cfg.get("extra_stage_suffixes", []))
    inspect_symlinks = {n: True for n in cfg.get("inspect_symlinks", [])}

    ws_root = rctx.path(rctx.attr._root_marker).dirname
    ws_real_prefix = str(ws_root.realpath).rstrip("/") + "/"
    stack = [(ws_root, "")]
    collected = []
    extra_collected = []
    all_files = []
    shallow_subdirs = []
    symlink_targets = {}

    for _ in range(100000):
        if not stack:
            break
        dir_path, rel_prefix = stack.pop()
        rctx.watch(dir_path)
        entries = sorted(dir_path.readdir(), key = lambda p: p.basename)
        sub_dirs = []
        for entry in entries:
            name = entry.basename
            if name.startswith(".") or name.startswith("bazel-"):
                continue
            rel = (rel_prefix + "/" + name) if rel_prefix else name
            if name in inspect_symlinks:
                all_files.append(rel)
                _record_symlink_target(entry, rel, ws_real_prefix, symlink_targets)
                continue
            if entry.is_dir:
                if rel in shallow_dirs:
                    # Inspect depth 1 only (e.g., submodule roots and top-level docs)
                    # without ever descending into external submodule trees.
                    rctx.watch(entry)
                    for child in sorted(entry.readdir(), key = lambda p: p.basename):
                        cname = child.basename
                        if cname.startswith("."):
                            continue
                        crel = rel + "/" + cname
                        if cname in inspect_symlinks:
                            all_files.append(crel)
                            _record_symlink_target(child, crel, ws_real_prefix, symlink_targets)
                            continue
                        if child.is_dir:
                            shallow_subdirs.append(crel)
                        elif cname not in skip_files and not any([cname.endswith(sfx) for sfx in skip_file_suffixes]):
                            all_files.append(crel)
                            if _is_starlark_file(cname, exact_names, suffixes):
                                collected.append((crel, child))
                            if _should_stage_extra(crel, cname, extra_exact, extra_prefixes, extra_suffixes):
                                extra_collected.append((crel, child))
                    continue
                if name in skip_dirs or rel in skip_rel_dirs:
                    continue
                sub_dirs.append((entry, rel))
            elif name not in skip_files and not any([name.endswith(sfx) for sfx in skip_file_suffixes]):
                all_files.append(rel)
                if _is_starlark_file(name, exact_names, suffixes):
                    collected.append((rel, entry))
                if _should_stage_extra(rel, name, extra_exact, extra_prefixes, extra_suffixes):
                    extra_collected.append((rel, entry))
        for item in reversed(sub_dirs):
            stack.append(item)

    collected = sorted(collected, key = lambda item: item[0])
    manifest = {}
    staged_srcs = []
    kotlin_analysis_targets = []
    for idx, (rel, src_path) in enumerate(collected):
        prefix = "srcs/f" + str(idx)

        # Avoid literal BUILD / BUILD.bazel basenames inside srcs/ so Bazel never treats
        # staged inputs as subpackages.
        if src_path.basename in ("BUILD", "BUILD.bazel"):
            staged = prefix + ".BUILD.bazel"
            if not rel.startswith("3rdparty/"):
                pkg = rel.rsplit("/", 1)[0] if "/" in rel else ""
                _collect_kotlin_analysis_targets(pkg, rctx.read(src_path), kotlin_analysis_targets)
        else:
            staged = prefix + "_" + src_path.basename
        rctx.symlink(src_path, staged)
        manifest[staged] = rel
        staged_srcs.append(staged)

    kotlin_analysis_targets = sorted({t: True for t in kotlin_analysis_targets}.keys())
    extra_collected = sorted(extra_collected, key = lambda item: item[0])
    extra_manifest = {}
    staged_extra = []
    for idx, (rel, src_path) in enumerate(extra_collected):
        staged = "extra/e" + str(idx) + "_" + src_path.basename
        rctx.symlink(src_path, staged)
        extra_manifest[staged] = rel
        staged_extra.append(staged)

    dir_set = {}
    for rel in all_files:
        _add_ancestors(rel, dir_set, include_self = False)
    for rel in shallow_subdirs:
        _add_ancestors(rel, dir_set, include_self = True)

    all_dirs = sorted(dir_set.keys())
    top_dir_set = {}
    for d in all_dirs:
        top_dir_set[d.split("/", 1)[0]] = True

    layout_manifest = {
        "top_dirs": sorted(top_dir_set.keys()),
        "dirs": all_dirs,
        "files": sorted(all_files),
        "symlink_targets": {k: symlink_targets[k] for k in sorted(symlink_targets.keys())},
    }

    rctx.file("manifest.json", json.encode_indent(manifest, indent = "  ") + "\n", executable = False)
    rctx.file("extra_manifest.json", json.encode_indent(extra_manifest, indent = "  ") + "\n", executable = False)
    rctx.file("layout_manifest.json", json.encode_indent(layout_manifest, indent = "  ") + "\n", executable = False)
    rctx.file(
        "kotlin_analysis_targets.bzl",
        "KOTLIN_ANALYSIS_TARGETS = " + json.encode_indent(kotlin_analysis_targets, indent = "    ") + "\n",
        executable = False,
    )
    rctx.file(
        "BUILD.bazel",
        content = """package(default_visibility = ["//visibility:public"])

exports_files([
    "extra_manifest.json",
    "kotlin_analysis_targets.bzl",
    "layout_manifest.json",
    "manifest.json",
])

filegroup(
    name = "srcs",
    srcs = {srcs},
)

filegroup(
    name = "extra_srcs",
    srcs = {extra_srcs},
)
""".format(
            srcs = json.encode_indent(staged_srcs, indent = "    "),
            extra_srcs = json.encode_indent(staged_extra, indent = "    "),
        ),
        executable = False,
    )

_starlark_repo = repository_rule(
    implementation = _starlark_repo_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_walk_config": attr.label(default = Label("//bazel/lint:starlark_walk.json")),
        "_bazelignore": attr.label(default = Label("//:.bazelignore")),
    },
)

def _starlark_ext_impl(mctx):
    _starlark_repo(name = "workspace_starlark")
    return mctx.extension_metadata(reproducible = True)

starlark_sources = module_extension(
    implementation = _starlark_ext_impl,
)
