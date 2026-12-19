"""Bzlmod extension exposing all workspace Starlark files for hermetic buildifier lint."""

def _is_starlark_file(name, exact_names, suffixes):
    if name in exact_names:
        return True
    for sfx in suffixes:
        if name.endswith(sfx):
            return True
    return False

def _starlark_repo_impl(rctx):
    cfg = json.decode(rctx.read(rctx.attr._walk_config))
    skip_dirs = {d: True for d in cfg["skip_dirs"]}
    skip_rel_dirs = {d: True for d in cfg["skip_rel_dirs"]}
    exact_names = {n: True for n in cfg["starlark_exact_names"]}
    suffixes = tuple(cfg["starlark_suffixes"])

    ws_root = rctx.path(rctx.attr._root_marker).dirname
    stack = [(ws_root, "")]
    collected = []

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
            if entry.is_dir:
                if name in skip_dirs or rel in skip_rel_dirs:
                    continue
                sub_dirs.append((entry, rel))
            elif _is_starlark_file(name, exact_names, suffixes):
                collected.append((rel, entry))
        for item in reversed(sub_dirs):
            stack.append(item)

    collected = sorted(collected, key = lambda item: item[0])
    manifest = {}
    staged_srcs = []
    for idx, (rel, src_path) in enumerate(collected):
        prefix = "srcs/f" + str(idx)

        # Avoid literal BUILD / BUILD.bazel basenames inside srcs/ so Bazel never treats
        # staged inputs as subpackages.
        if src_path.basename in ("BUILD", "BUILD.bazel"):
            staged = prefix + ".BUILD.bazel"
        else:
            staged = prefix + "_" + src_path.basename
        rctx.symlink(src_path, staged)
        manifest[staged] = rel
        staged_srcs.append(staged)

    rctx.file("manifest.json", json.encode_indent(manifest, indent = "  ") + "\n", executable = False)
    rctx.file(
        "BUILD.bazel",
        content = """package(default_visibility = ["//visibility:public"])

exports_files(["manifest.json"])

filegroup(
    name = "srcs",
    srcs = {srcs},
)
""".format(srcs = json.encode_indent(staged_srcs, indent = "    ")),
        executable = False,
    )

_starlark_repo = repository_rule(
    implementation = _starlark_repo_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_walk_config": attr.label(default = Label("//bazel/lint:starlark_walk.json")),
    },
)

def _starlark_ext_impl(mctx):
    _starlark_repo(name = "workspace_starlark")
    return mctx.extension_metadata(reproducible = True)

starlark_sources = module_extension(
    implementation = _starlark_ext_impl,
)
