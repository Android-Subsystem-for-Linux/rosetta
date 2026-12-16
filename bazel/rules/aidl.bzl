"""Hermetic AIDL codegen rules for Java/Kotlin srcjars and Android NDK C++ Binder libraries."""

load("@rules_cc//cc:defs.bzl", "cc_library")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")

AidlInfo = provider(
    doc = "Transitive AIDL import roots and source files.",
    fields = ["import_roots", "aidl_files"],
)

def _collect_aidl_inputs(ctx):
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
    return roots, all_aidl_files

def _aidl_srcjar_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")
    roots, all_aidl_files = _collect_aidl_inputs(ctx)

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

def _aidl_ndk_codegen_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    sdk_extras = ctx.toolchains["//bazel/toolchains/android_sdk:extras_toolchain_type"].extras
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    out_inc = ctx.actions.declare_directory(ctx.attr.name + "_include")
    out_cc = ctx.actions.declare_file(ctx.attr.name + ".cc")
    roots, all_aidl_files = _collect_aidl_inputs(ctx)
    ndk_cpp_hdrs = sdk_extras.libbinder_ndk_cpp_hdrs.to_list()

    script = """
import os, shutil, subprocess, sys, tempfile

aidl_bin, min_sdk, out_inc, out_cc = sys.argv[1:5]
rest = sys.argv[5:]
sep1 = rest.index("--hdrs--")
includes = rest[:sep1]
rest2 = rest[sep1 + 1:]
sep2 = rest2.index("--srcs--")
ndk_hdrs = rest2[:sep2]
srcs = rest2[sep2 + 1:]

android_inc = os.path.join(out_inc, "android")
os.makedirs(android_inc, exist_ok=True)
for hdr in ndk_hdrs:
    shutil.copyfile(hdr, os.path.join(android_inc, os.path.basename(hdr)))

with tempfile.TemporaryDirectory() as td_cpp:
    for src in srcs:
        cmd = [
            aidl_bin,
            "--lang=ndk",
            "--min_sdk_version=" + min_sdk,
        ]
        for inc in includes:
            cmd.append("-I" + inc)
        cmd.extend(["-h", out_inc, "-o", td_cpp, src])
        subprocess.run(cmd, check=True)

    cpp_files = []
    for root, _, files in os.walk(td_cpp):
        for fn in files:
            if fn.endswith(".cpp"):
                full = os.path.join(root, fn)
                rel = os.path.relpath(full, td_cpp).replace(os.sep, "/")
                cpp_files.append((rel, full))
    cpp_files.sort()

    with open(out_cc, "wb") as out_f:
        for idx, (_, full) in enumerate(cpp_files):
            if idx > 0:
                out_f.write(b"\\n")
            with open(full, "rb") as in_f:
                out_f.write(in_f.read())
"""
    args = (
        [
            "-c",
            script,
            android_sdk.aidl.executable.path,
            str(ctx.attr.min_sdk_version),
            out_inc.path,
            out_cc.path,
        ] +
        roots +
        ["--hdrs--"] +
        [f.path for f in ndk_cpp_hdrs] +
        ["--srcs--"] +
        [f.path for f in ctx.files.srcs]
    )

    ctx.actions.run(
        mnemonic = "AidlNdkCodegen",
        progress_message = "Generating NDK Binder C++ bindings from AIDL for %{label}",
        executable = py_exe,
        arguments = args,
        inputs = depset(transitive = [all_aidl_files, sdk_extras.libbinder_ndk_cpp_hdrs]),
        tools = [android_sdk.aidl],
        outputs = [out_inc, out_cc],
    )

    return [
        DefaultInfo(files = depset([out_inc, out_cc])),
        OutputGroupInfo(
            cc_srcs = depset([out_cc]),
            include_dir = depset([out_inc]),
        ),
        AidlInfo(import_roots = roots, aidl_files = all_aidl_files),
    ]

_aidl_ndk_codegen = rule(
    implementation = _aidl_ndk_codegen_impl,
    attrs = {
        "srcs": attr.label_list(allow_files = [".aidl"], mandatory = True),
        "parcelables": attr.label_list(allow_files = [".aidl"]),
        "import_root": attr.string(default = "src/main/aidl"),
        "min_sdk_version": attr.int(default = ANDROID_MIN_SDK),
        "deps": attr.label_list(providers = [AidlInfo]),
    },
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
        "//bazel/toolchains/android_sdk:extras_toolchain_type",
        "@rules_python//python:toolchain_type",
    ],
)

def aidl_ndk_library(
        name,
        srcs,
        parcelables = [],
        import_root = "src/main/aidl",
        min_sdk_version = ANDROID_MIN_SDK,
        aidl_deps = [],
        deps = [],
        target_compatible_with = ["@platforms//os:android"],
        visibility = None):
    """Generates and compiles an Android NDK Binder (`libbinder_ndk`) C++ interface library from `.aidl` files."""
    codegen_name = name + "_codegen"
    cc_srcs_name = name + "_cc_srcs"
    include_dir_name = name + "_include_dir"

    _aidl_ndk_codegen(
        name = codegen_name,
        srcs = srcs,
        parcelables = parcelables,
        import_root = import_root,
        min_sdk_version = min_sdk_version,
        deps = aidl_deps,
        visibility = ["//visibility:private"],
    )

    native.filegroup(
        name = cc_srcs_name,
        srcs = [":" + codegen_name],
        output_group = "cc_srcs",
        visibility = ["//visibility:private"],
    )

    native.filegroup(
        name = include_dir_name,
        srcs = [":" + codegen_name],
        output_group = "include_dir",
        visibility = visibility,
    )

    cc_library(
        name = name,
        srcs = [":" + cc_srcs_name],
        hdrs = [":" + include_dir_name],
        includes = [codegen_name + "_include"],
        copts = ["-std=c++20"],
        linkopts = ["-lbinder_ndk"],
        deps = deps,
        target_compatible_with = target_compatible_with,
        visibility = visibility,
    )
