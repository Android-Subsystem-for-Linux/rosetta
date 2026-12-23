"""Generic Bazel rule extracting JNI shared libraries and assets from Android AARs."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _aar_jni_libs_impl(ctx):
    aar = ctx.file.aar
    abi = ctx.attr.abi
    py3 = resolve_exec_py3(ctx)

    args = [ctx.file._script.path, aar.path, abi]
    outputs = []
    out_groups = {}

    for lib_name in ctx.attr.libs:
        out_file = ctx.actions.declare_file("%s/%s" % (ctx.label.name, lib_name))
        outputs.append(out_file)
        out_groups[lib_name] = depset([out_file])
        args.extend(["--lib", "%s=%s" % (lib_name, out_file.path)])

    for entry_path, out_name in sorted(ctx.attr.extra_files.items()):
        out_file = ctx.actions.declare_file("%s/%s" % (ctx.label.name, out_name))
        outputs.append(out_file)
        out_groups[out_name] = depset([out_file])
        args.extend(["--extra", "%s=%s" % (entry_path, out_file.path)])

    default_files = list(outputs)
    if ctx.attr.extract_headers:
        headers_dir = ctx.actions.declare_directory(ctx.label.name + "_headers")
        outputs.append(headers_dir)
        out_groups["headers"] = depset([headers_dir])
        args.extend(["--headers-dir", headers_dir.path])

    ctx.actions.run(
        mnemonic = "ExtractAarJni",
        progress_message = "Extracting JNI (%s) from %s" % (abi, aar.basename),
        executable = py3.executable,
        arguments = args,
        inputs = [ctx.file._script, aar],
        tools = [py3.files],
        outputs = outputs,
    )

    return [
        DefaultInfo(files = depset(default_files)),
        OutputGroupInfo(**out_groups),
    ]

aar_jni_libs = rule(
    implementation = _aar_jni_libs_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        aar = attr.label(
            mandatory = True,
            allow_single_file = [".aar"],
        ),
        abi = attr.string(mandatory = True),
        libs = attr.string_list(mandatory = True),
        extra_files = attr.string_dict(default = {}),
        extract_headers = attr.bool(default = False),
        _script = attr.label(
            default = Label("//bazel/rules:extract_aar_jni.py"),
            allow_single_file = True,
        ),
    ),
)
