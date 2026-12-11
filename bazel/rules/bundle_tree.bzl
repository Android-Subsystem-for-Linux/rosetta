"""Rule that assembles mapped files and directories into one Bazel TreeArtifact."""

def _rel_in_package(f):
    path = f.short_path
    if path.startswith("../"):
        # External repo short_path is "../<repo_name>/<rel>"
        rest = path[3:]
        slash = rest.find("/")
        path = rest[slash + 1:] if slash >= 0 else rest
    pkg = f.owner.package
    if pkg and path.startswith(pkg + "/"):
        path = path[len(pkg) + 1:]
    return path

def _bundle_tree_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    spec_file = ctx.actions.declare_file(ctx.label.name + ".bundle_spec.json")

    inputs = []
    validations = []
    file_entries = []
    for target, dest_rel in ctx.attr.files.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("bundle_tree.files entry {} must produce exactly 1 file, got {}".format(target.label, len(files)))
        f = files[0]
        inputs.append(f)
        file_entries.append([f.path, dest_rel])
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)

    tree_entries = []
    for target, dest_prefix in ctx.attr.trees.items():
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)
        for f in target.files.to_list():
            inputs.append(f)
            if f.is_directory:
                tree_entries.append([f.path, dest_prefix])
            else:
                rel = _rel_in_package(f)
                dest = (dest_prefix.rstrip("/") + "/" + rel) if dest_prefix else rel
                file_entries.append([f.path, dest])

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "files": file_entries,
            "trees": tree_entries,
            "executables": list(ctx.attr.executables),
            "executable_prefixes": list(ctx.attr.executable_prefixes),
            "symlinks": dict(ctx.attr.symlinks),
            "empty_dirs": list(ctx.attr.empty_dirs),
            "sha256sums": ctx.attr.sha256sums,
        }),
    )

    py_toolchain = ctx.toolchains["@rules_python//python:toolchain_type"]
    py_exe = py_toolchain.py3_runtime.interpreter_path

    ctx.actions.run(
        executable = py_exe,
        arguments = [ctx.file._script.path, spec_file.path, out_dir.path],
        inputs = depset(direct = inputs + [spec_file, ctx.file._script]),
        outputs = [out_dir],
        mnemonic = "BundleTree",
        progress_message = "Staging Bazel bundle %s" % ctx.label,
    )
    providers = [DefaultInfo(files = depset([out_dir]))]
    if validations:
        providers.append(OutputGroupInfo(_validation = depset(transitive = validations)))
    return providers

bundle_tree = rule(
    implementation = _bundle_tree_impl,
    attrs = {
        "files": attr.label_keyed_string_dict(allow_files = True),
        "trees": attr.label_keyed_string_dict(allow_files = True),
        "executables": attr.string_list(),
        "executable_prefixes": attr.string_list(),
        "symlinks": attr.string_dict(),
        "empty_dirs": attr.string_list(),
        "sha256sums": attr.bool(default = False),
        "_script": attr.label(
            default = Label("//bazel/rules:stage_bundle.py"),
            allow_single_file = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
