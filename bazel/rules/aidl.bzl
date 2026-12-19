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

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("srcjar")
    args.add("--aidl", android_sdk.aidl.executable)
    args.add("--framework-aidl", android_sdk.framework_aidl)
    args.add("--out-jar", out_srcjar)
    args.add_all(roots, before_each = "--include")
    args.add("--")
    args.add_all(ctx.files.srcs)

    ctx.actions.run(
        mnemonic = "AidlSrcjar",
        progress_message = "Compiling AIDL interfaces to srcjar for %{label}",
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            [ctx.file._script, ctx.file._pack_zip, android_sdk.framework_aidl],
            transitive = [all_aidl_files],
        ),
        tools = [android_sdk.aidl],
        outputs = [out_srcjar],
        env = {"PYTHONPATH": "."},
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
        "_script": attr.label(default = Label("//bazel/rules:aidl_codegen.py"), allow_single_file = True),
        "_pack_zip": attr.label(default = Label("//bazel/rules:pack_zip.py"), allow_single_file = True),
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

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("ndk")
    args.add("--aidl", android_sdk.aidl.executable)
    args.add("--min-sdk", str(ctx.attr.min_sdk_version))
    args.add("--out-include", out_inc.path)
    args.add("--out-cc", out_cc)
    args.add_all(roots, before_each = "--include")
    args.add_all(sdk_extras.libbinder_ndk_cpp_hdrs, before_each = "--ndk-hdr")
    args.add("--")
    args.add_all(ctx.files.srcs)

    ctx.actions.run(
        mnemonic = "AidlNdkCodegen",
        progress_message = "Generating NDK Binder C++ bindings from AIDL for %{label}",
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            [ctx.file._script, ctx.file._pack_zip],
            transitive = [all_aidl_files, sdk_extras.libbinder_ndk_cpp_hdrs],
        ),
        tools = [android_sdk.aidl],
        outputs = [out_inc, out_cc],
        env = {"PYTHONPATH": "."},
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
        "_script": attr.label(default = Label("//bazel/rules:aidl_codegen.py"), allow_single_file = True),
        "_pack_zip": attr.label(default = Label("//bazel/rules:pack_zip.py"), allow_single_file = True),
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
