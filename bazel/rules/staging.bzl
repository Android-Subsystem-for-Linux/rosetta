"""Shared Starlark helpers for single-file extraction and directory/tree staging."""

load(":transitions.bzl", "strip_external_repo_prefix")

def rel_in_package(f):
    """Returns `f`'s path relative to its owning package (stripping any external repo prefix)."""
    path = strip_external_repo_prefix(f)
    pkg = f.owner.package
    if pkg and path.startswith(pkg + "/"):
        path = path[len(pkg) + 1:]
    return path

def expect_single_file(target, context = ""):
    """Returns the sole File provided by `target`, failing if it does not produce exactly 1 file."""
    files = target[DefaultInfo].files.to_list()
    if len(files) != 1:
        prefix = (context + " ") if context else ""
        fail("{}target {} must produce exactly 1 file, got {}".format(prefix, target.label, len(files)))
    return files[0]

def collect_staged_entries(files_dict, trees_dict, context = ""):
    """Collects mapped single files, directories/trees, input Files, and `_validation` depsets."""
    inputs = []
    validations = []
    file_entries = []
    tree_entries = []

    files_ctx = (context + ".files") if context else "files"
    for target, dest_rel in files_dict.items():
        f = expect_single_file(target, files_ctx)
        inputs.append(f)
        file_entries.append((f, dest_rel))
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)

    for target, dest_prefix in trees_dict.items():
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)
        for f in target[DefaultInfo].files.to_list():
            inputs.append(f)
            if f.is_directory:
                tree_entries.append((f, dest_prefix))
            else:
                rel = rel_in_package(f)
                dest = (dest_prefix.rstrip("/") + "/" + rel) if dest_prefix else rel
                file_entries.append((f, dest))

    return struct(
        files = file_entries,
        trees = tree_entries,
        inputs = inputs,
        validations = validations,
    )

def _file_paths_manifest_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name + ".json")
    paths = sorted({f.short_path: True for f in ctx.files.srcs}.keys())
    ctx.actions.write(out, json.encode_indent(paths, indent = "  ") + "\n")
    return [DefaultInfo(files = depset([out]))]

file_paths_manifest = rule(
    implementation = _file_paths_manifest_impl,
    doc = "Emits a sorted JSON list of short_paths for all files provided by `srcs`.",
    attrs = {
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "out": attr.string(default = ""),
    },
)
