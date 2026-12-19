"""Rule that assembles mapped files and directories into one Bazel TreeArtifact."""

load(":staging.bzl", "collect_staged_entries")

def _bundle_tree_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    spec_file = ctx.actions.declare_file(ctx.label.name + ".bundle_spec.json")
    staged = collect_staged_entries(ctx.attr.files, ctx.attr.trees, context = "bundle_tree")

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "files": [[f.path, dest] for f, dest in staged.files],
            "trees": [[f.path, prefix] for f, prefix in staged.trees],
            "sha256sums": ctx.attr.sha256sums,
        }),
    )

    py_toolchain = ctx.toolchains["@rules_python//python:toolchain_type"]
    py_exe = py_toolchain.py3_runtime.interpreter_path

    ctx.actions.run(
        executable = py_exe,
        arguments = [ctx.file._script.path, spec_file.path, out_dir.path],
        inputs = depset(direct = staged.inputs + [spec_file, ctx.file._script]),
        outputs = [out_dir],
        mnemonic = "BundleTree",
        progress_message = "Staging Bazel bundle %s" % ctx.label,
    )
    providers = [DefaultInfo(files = depset([out_dir]))]
    if staged.validations:
        providers.append(OutputGroupInfo(_validation = depset(transitive = staged.validations)))
    return providers

bundle_tree = rule(
    implementation = _bundle_tree_impl,
    attrs = {
        "files": attr.label_keyed_string_dict(allow_files = True),
        "trees": attr.label_keyed_string_dict(allow_files = True),
        "sha256sums": attr.bool(default = False),
        "_script": attr.label(
            default = Label("//bazel/rules:stage_bundle.py"),
            allow_single_file = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
