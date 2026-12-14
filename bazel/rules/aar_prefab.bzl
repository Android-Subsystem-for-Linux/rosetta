"""Generic Bazel rule extracting Prefab C/C++ headers and static libraries from Android AARs."""

def _aar_prefab_static_impl(ctx):
    aar = ctx.file.aar
    module = ctx.attr.module_name
    abi = ctx.attr.abi
    lib_name = ctx.attr.static_lib_name
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    include_dir = ctx.actions.declare_directory(ctx.label.name + "_include")
    static_lib = ctx.actions.declare_file(lib_name)

    script = """
import os, sys, zipfile

aar_path, module_name, abi, lib_name, out_inc, out_lib = sys.argv[1:7]
inc_prefix = "prefab/modules/{}/include/".format(module_name)
lib_entry = "prefab/modules/{}/libs/android.{}/{}".format(module_name, abi, lib_name)

os.makedirs(out_inc, exist_ok=True)
found_lib = False
header_count = 0

with zipfile.ZipFile(aar_path, "r") as zf:
    for info in zf.infolist():
        name = info.filename
        if name == lib_entry:
            os.makedirs(os.path.dirname(out_lib), exist_ok=True)
            with open(out_lib, "wb") as f:
                f.write(zf.read(info))
            found_lib = True
        elif name.startswith(inc_prefix) and not info.is_dir():
            rel = name[len(inc_prefix):]
            if not rel or rel.startswith("/") or ".." in rel.split("/"):
                raise RuntimeError("unsafe prefab header path: " + name)
            dst = os.path.join(out_inc, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            with open(dst, "wb") as f:
                f.write(zf.read(info))
            header_count += 1

if not found_lib:
    raise RuntimeError("prefab static lib not found in AAR: " + lib_entry)
if header_count == 0:
    raise RuntimeError("no prefab headers found in AAR under: " + inc_prefix)
"""

    ctx.actions.run(
        mnemonic = "ExtractAarPrefab",
        progress_message = "Extracting Prefab module %s (%s) from %s" % (module, abi, aar.basename),
        executable = py_exe,
        arguments = ["-c", script, aar.path, module, abi, lib_name, include_dir.path, static_lib.path],
        inputs = [aar],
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
    attrs = {
        "aar": attr.label(
            mandatory = True,
            allow_single_file = [".aar"],
        ),
        "module_name": attr.string(mandatory = True),
        "abi": attr.string(mandatory = True),
        "static_lib_name": attr.string(mandatory = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
