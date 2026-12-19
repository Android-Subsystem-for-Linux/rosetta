"""Generic Bazel rule extracting Prefab C/C++ headers and static libraries from Android AARs."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _aar_prefab_static_impl(ctx):
    aar = ctx.file.aar
    module = ctx.attr.module_name
    abi = ctx.attr.abi
    lib_name = ctx.attr.static_lib_name
    py3 = resolve_exec_py3(ctx)

    include_dir = ctx.actions.declare_directory(ctx.label.name + "_include")
    static_lib = ctx.actions.declare_file(lib_name)

    ctx.actions.run(
        mnemonic = "ExtractAarPrefab",
        progress_message = "Extracting Prefab module %s (%s) from %s" % (module, abi, aar.basename),
        executable = py3.executable,
        arguments = [
            ctx.file._script.path,
            aar.path,
            module,
            abi,
            lib_name,
            include_dir.path,
            static_lib.path,
        ],
        inputs = [ctx.file._script, aar],
        tools = [py3.files],
        outputs = [include_dir, static_lib],
    )

    return [
        DefaultInfo(files = depset([static_lib, include_dir])),
        OutputGroupInfo(
            include_dir = depset([include_dir]),
            static_lib = depset([static_lib]),
        ),
    ]

aar_prefab_static = rule(
    implementation = _aar_prefab_static_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        aar = attr.label(
            mandatory = True,
            allow_single_file = [".aar"],
        ),
        module_name = attr.string(mandatory = True),
        abi = attr.string(mandatory = True),
        static_lib_name = attr.string(mandatory = True),
        _script = attr.label(
            default = Label("//bazel/rules:extract_aar_prefab.py"),
            allow_single_file = True,
        ),
    ),
)
