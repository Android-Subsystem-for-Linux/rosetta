"""Hermetic AIDL-to-srcjar rule for joint Kotlin+Java compilation (supports Kotlin @Parcelize parcelables)."""

AidlInfo = provider(
    fields = ["import_roots", "aidl_files"],
)

def _aidl_srcjar_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")

    local_root = ctx.label.package + "/" + ctx.attr.import_root.strip("/")
    roots = [local_root]
    dep_files = []
    for d in ctx.attr.deps:
        if AidlInfo in d:
            roots.extend(d[AidlInfo].import_roots)
            dep_files.append(d[AidlInfo].aidl_files)

    all_aidl_files = depset(
        ctx.files.srcs + ctx.files.parcelables,
        transitive = dep_files,
    )

    script = """
import os, subprocess, sys, tempfile, zipfile

aidl_bin, fw_aidl, out_jar = sys.argv[1:4]
rest = sys.argv[4:]
sep = rest.index("--")
includes = rest[:sep]
srcs = rest[sep + 1:]

with tempfile.TemporaryDirectory() as td:
    for src in srcs:
        cmd = [aidl_bin, "-p" + fw_aidl]
        for inc in includes:
            cmd.append("-I" + inc)
        cmd.extend(["-o" + td, src])
        subprocess.run(cmd, check=True)
    entries = []
    for root, _, files in os.walk(td):
        for fn in files:
            if fn.endswith(".java"):
                full = os.path.join(root, fn)
                rel = os.path.relpath(full, td).replace(os.sep, "/")
                entries.append((rel, full))
    entries.sort()
    with zipfile.ZipFile(out_jar, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for rel, full in entries:
            zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
            with open(full, "rb") as f:
                zf.writestr(zi, f.read())
"""
    args = [
        "-c",
        script,
        android_sdk.aidl.executable.path,
        android_sdk.framework_aidl.path,
        out_srcjar.path,
    ] + roots + ["--"] + [f.path for f in ctx.files.srcs]

    ctx.actions.run(
        mnemonic = "AidlSrcjar",
        progress_message = "Compiling AIDL interfaces to srcjar for %{label}",
        executable = py_exe,
        arguments = args,
        inputs = depset([android_sdk.framework_aidl], transitive = [all_aidl_files]),
        tools = [android_sdk.aidl],
        outputs = [out_srcjar],
    )

    return [
        DefaultInfo(files = depset([out_srcjar])),
        AidlInfo(import_roots = roots, aidl_files = all_aidl_files),
    ]

aidl_srcjar = rule(
    implementation = _aidl_srcjar_impl,
    attrs = {
        "srcs": attr.label_list(allow_files = [".aidl"], mandatory = True),
        "parcelables": attr.label_list(allow_files = [".aidl"]),
        "import_root": attr.string(default = "src/main/aidl"),
        "deps": attr.label_list(providers = [AidlInfo]),
    },
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
        "@rules_python//python:toolchain_type",
    ],
)
