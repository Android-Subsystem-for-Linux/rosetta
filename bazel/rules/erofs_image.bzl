"""Rules for declaring read-only EROFS layers and packing deterministic EROFS images."""

ErofsLayerInfo = provider(
    doc = "Read-only filesystem layer inputs, permissions, symlinks, and empty directories.",
    fields = {
        "files": "List of (File, dest_rel) tuples.",
        "trees": "List of (File, dest_prefix) tuples.",
        "manifests": "List of JSON manifest Files declaring executables and symlinks.",
        "executables": "List of layer-relative executable file paths.",
        "executable_prefixes": "List of layer-relative directory prefixes whose files are executable.",
        "symlinks": "Dict mapping layer-relative symlink paths to targets.",
        "empty_dirs": "List of layer-relative empty directory paths.",
        "inputs": "depset of all input Files.",
        "validations": "depset of transitive _validation outputs.",
    },
)

def _rel_in_package(f):
    path = f.short_path
    if path.startswith("../"):
        rest = path[3:]
        slash = rest.find("/")
        path = rest[slash + 1:] if slash >= 0 else rest
    pkg = f.owner.package
    if pkg and path.startswith(pkg + "/"):
        path = path[len(pkg) + 1:]
    return path

def _erofs_layer_impl(ctx):
    inputs = []
    validations = []
    file_entries = []
    for target, dest_rel in ctx.attr.files.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("erofs_layer.files entry {} must produce exactly 1 file, got {}".format(target.label, len(files)))
        f = files[0]
        inputs.append(f)
        file_entries.append((f, dest_rel))
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)

    tree_entries = []
    for target, dest_prefix in ctx.attr.trees.items():
        if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "_validation"):
            validations.append(target[OutputGroupInfo]._validation)
        for f in target.files.to_list():
            inputs.append(f)
            if f.is_directory:
                tree_entries.append((f, dest_prefix))
            else:
                rel = _rel_in_package(f)
                dest = (dest_prefix.rstrip("/") + "/" + rel) if dest_prefix else rel
                file_entries.append((f, dest))

    manifests = list(ctx.files.manifests)
    inputs.extend(manifests)

    providers = [
        DefaultInfo(files = depset(inputs)),
        ErofsLayerInfo(
            files = file_entries,
            trees = tree_entries,
            manifests = manifests,
            executables = list(ctx.attr.executables),
            executable_prefixes = list(ctx.attr.executable_prefixes),
            symlinks = dict(ctx.attr.symlinks),
            empty_dirs = list(ctx.attr.empty_dirs),
            inputs = depset(inputs),
            validations = depset(transitive = validations),
        ),
    ]
    if validations:
        providers.append(OutputGroupInfo(_validation = depset(transitive = validations)))
    return providers

erofs_layer = rule(
    implementation = _erofs_layer_impl,
    attrs = {
        "files": attr.label_keyed_string_dict(allow_files = True),
        "trees": attr.label_keyed_string_dict(allow_files = True),
        "manifests": attr.label_list(allow_files = [".json"]),
        "executables": attr.string_list(),
        "executable_prefixes": attr.string_list(),
        "symlinks": attr.string_dict(),
        "empty_dirs": attr.string_list(),
    },
)

def _erofs_image_impl(ctx):
    out_name = ctx.attr.out if ctx.attr.out else ctx.attr.name + ".erofs"
    out_file = ctx.actions.declare_file(out_name)
    spec_file = ctx.actions.declare_file(ctx.label.name + ".erofs_spec.json")

    input_sets = []
    validation_sets = []
    layer_specs = []

    # Sort by (mount_prefix, label) for deterministic spec generation.
    layer_items = sorted(
        ctx.attr.layers.items(),
        key = lambda item: (item[1], str(item[0].label)),
    )
    for target, mount_prefix in layer_items:
        info = target[ErofsLayerInfo]
        input_sets.append(info.inputs)
        if info.validations:
            validation_sets.append(info.validations)
        layer_specs.append({
            "prefix": mount_prefix,
            "files": [[f.path, dest] for f, dest in info.files],
            "trees": [[f.path, pref] for f, pref in info.trees],
            "manifests": [m.path for m in info.manifests],
            "executables": info.executables,
            "executable_prefixes": info.executable_prefixes,
            "symlinks": info.symlinks,
            "empty_dirs": info.empty_dirs,
        })

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "block_size": ctx.attr.block_size,
            "layers": layer_specs,
            "empty_dirs": list(ctx.attr.empty_dirs),
        }),
    )

    ctx.actions.run(
        executable = ctx.executable._packer,
        arguments = [spec_file.path, out_file.path],
        inputs = depset(direct = [spec_file], transitive = input_sets),
        outputs = [out_file],
        mnemonic = "ErofsPack",
        progress_message = "Packing EROFS image %s" % ctx.label,
    )
    providers = [DefaultInfo(files = depset([out_file]))]
    if validation_sets:
        providers.append(OutputGroupInfo(_validation = depset(transitive = validation_sets)))
    return providers

erofs_image = rule(
    implementation = _erofs_image_impl,
    attrs = {
        "layers": attr.label_keyed_string_dict(providers = [ErofsLayerInfo], mandatory = True),
        "empty_dirs": attr.string_list(),
        "block_size": attr.int(default = 16384),
        "out": attr.string(default = ""),
        "_packer": attr.label(
            default = Label("//tools/erofs-packer:erofs_packer_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
