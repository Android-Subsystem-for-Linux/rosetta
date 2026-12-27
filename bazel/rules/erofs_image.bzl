"""Rules for declaring read-only EROFS layers and packing deterministic EROFS images."""

load(":staging.bzl", "collect_staged_entries")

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

def _erofs_layer_impl(ctx):
    staged = collect_staged_entries(ctx.attr.files, ctx.attr.trees, context = "erofs_layer")
    manifests = list(ctx.files.manifests)
    inputs = staged.inputs + manifests

    providers = [
        DefaultInfo(files = depset(inputs)),
        ErofsLayerInfo(
            files = staged.files,
            trees = staged.trees,
            manifests = manifests,
            executables = list(ctx.attr.executables),
            executable_prefixes = list(ctx.attr.executable_prefixes),
            symlinks = dict(ctx.attr.symlinks),
            empty_dirs = list(ctx.attr.empty_dirs),
            inputs = depset(inputs),
            validations = depset(transitive = staged.validations),
        ),
    ]
    if staged.validations:
        providers.append(OutputGroupInfo(_validation = depset(transitive = staged.validations)))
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

def _erofs_elf_so_impl(ctx):
    soname = ctx.attr.soname
    if not soname or "/" in soname or "\\" in soname or not soname.endswith(".so"):
        fail("erofs_elf_so %s invalid soname %r" % (ctx.label, soname))
    out_name = ctx.attr.out if ctx.attr.out else soname
    out_file = ctx.actions.declare_file(out_name)

    args = [
        "--wrap-elf",
        "--note-name",
        ctx.attr.note_name,
        "--note-type",
        ctx.attr.note_type,
        "--note-version",
        str(ctx.attr.note_version),
        "--note-section",
        ctx.attr.note_section,
        "--data-section",
        ctx.attr.data_section,
        soname,
        ctx.file.image.path,
        out_file.path,
    ]
    ctx.actions.run(
        executable = ctx.executable._packer,
        arguments = args,
        inputs = [ctx.file.image],
        outputs = [out_file],
        mnemonic = "ErofsWrapElf",
        progress_message = "Wrapping EROFS image %s as %s" % (ctx.label, soname),
    )

    providers = [DefaultInfo(files = depset([out_file]))]
    if OutputGroupInfo in ctx.attr.image and hasattr(ctx.attr.image[OutputGroupInfo], "_validation"):
        providers.append(OutputGroupInfo(_validation = ctx.attr.image[OutputGroupInfo]._validation))
    return providers

erofs_elf_so = rule(
    implementation = _erofs_elf_so_impl,
    attrs = {
        "image": attr.label(allow_single_file = [".erofs"], mandatory = True),
        "soname": attr.string(mandatory = True),
        "out": attr.string(default = ""),
        "note_name": attr.string(default = "ASL_EROFS"),
        "note_type": attr.string(default = "0x41534c01"),
        "note_version": attr.int(default = 1),
        "note_section": attr.string(default = ".note.asl.erofs"),
        "data_section": attr.string(default = ".asl.erofs"),
        "_packer": attr.label(
            default = Label("//tools/erofs-packer:erofs_packer_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
