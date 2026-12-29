"""Generic Bazel rule generating a Kotlin `.srcjar` manifest of build-time file byte sizes."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _file_size_manifest_srcjar_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")

    inputs = [ctx.file._codegen]
    args = ctx.actions.args()
    args.add(ctx.file._codegen.path)
    args.add("--package-name", ctx.attr.package_name)
    args.add("--object-name", ctx.attr.object_name)
    args.add("--srcjar-out", out_srcjar.path)

    for target, logical_name in sorted(ctx.attr.files.items(), key = lambda kv: kv[1]):
        files = target.files.to_list()
        if len(files) != 1:
            fail(
                "file_size_manifest_srcjar files key %s must produce exactly 1 file, got %d" % (
                    target.label,
                    len(files),
                ),
            )
        f = files[0]
        inputs.append(f)
        args.add("--entry", "%s=%s" % (logical_name, f.path))

    ctx.actions.run(
        mnemonic = "FileSizeManifestSrcjar",
        progress_message = "Generating file size manifest %s.%s (%d entries)" % (
            ctx.attr.package_name,
            ctx.attr.object_name,
            len(ctx.attr.files),
        ),
        executable = py3.executable,
        arguments = [args],
        inputs = inputs,
        tools = [py3.files],
        outputs = [out_srcjar],
    )
    return [DefaultInfo(files = depset([out_srcjar]))]

file_size_manifest_srcjar = rule(
    implementation = _file_size_manifest_srcjar_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        package_name = attr.string(mandatory = True),
        object_name = attr.string(mandatory = True),
        files = attr.label_keyed_string_dict(
            mandatory = True,
            allow_files = True,
        ),
        _codegen = attr.label(
            default = Label("//bazel/rules:file_size_manifest_codegen.py"),
            allow_single_file = True,
        ),
    ),
)
