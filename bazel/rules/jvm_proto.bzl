"""Single-source Protobuf Java + gRPC Java + gRPC Kotlin library rule using //bazel/rules:protoc."""

load("@rules_java//java:defs.bzl", "java_library")
load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")

_CODEGEN_SCRIPT = """
import os, subprocess, sys, tempfile, zipfile

protoc, grpc_java, grpc_kt, java_out, kt_out = sys.argv[1:6]
rest = sys.argv[6:]
sep = rest.index("--")
includes = rest[:sep]
protos = rest[sep + 1:]

def pack_zip(src_dir, dest_zip):
    entries = []
    for root, _, files in os.walk(src_dir):
        for fn in files:
            full = os.path.join(root, fn)
            rel = os.path.relpath(full, src_dir).replace(os.sep, "/")
            entries.append((rel, full))
    entries.sort()
    with zipfile.ZipFile(dest_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for rel, full in entries:
            zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
            with open(full, "rb") as f:
                zf.writestr(zi, f.read())

with tempfile.TemporaryDirectory() as td:
    jdir = os.path.join(td, "java")
    os.makedirs(jdir)
    cmd = [protoc]
    for inc in includes:
        cmd.append("-I" + inc)
    cmd.append("--java_out=" + jdir)
    kdir = ""
    if kt_out:
        kdir = os.path.join(td, "kt")
        os.makedirs(kdir)
        cmd.extend([
            "--plugin=protoc-gen-grpc-java=" + os.path.abspath(grpc_java),
            "--plugin=protoc-gen-grpc-kt=" + os.path.abspath(grpc_kt),
            "--grpc-java_out=" + jdir,
            "--grpc-kt_out=" + kdir,
        ])
    cmd.extend(protos)
    subprocess.run(cmd, check=True)
    pack_zip(jdir, java_out)
    if kt_out:
        pack_zip(kdir, kt_out)
"""

def _jvm_proto_codegen_impl(ctx):
    with_grpc = ctx.attr.grpc
    java_srcjar = ctx.actions.declare_file(ctx.attr.name + "_java.srcjar")
    kt_srcjar = ctx.actions.declare_file(ctx.attr.name + "_kt.srcjar") if with_grpc else None

    proto_files = ctx.files.srcs
    proto_import_root = ctx.attr.import_root or ctx.label.package

    # Include protobuf well-known types directory from @protobuf
    wkt_roots = []
    seen = {}
    for f in ctx.files._wkt_protos:
        # e.g. external/protobuf+/src/google/protobuf/empty.proto -> external/protobuf+/src
        idx = f.path.find("/google/protobuf/")
        if idx > 0:
            root = f.path[:idx]
            if root not in seen:
                seen[root] = True
                wkt_roots.append(root)

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    tools = [ctx.attr._protoc[DefaultInfo].files_to_run]
    outputs = [java_srcjar]
    if with_grpc:
        tools.extend([
            ctx.attr.grpc_java[DefaultInfo].files_to_run,
            ctx.attr.grpc_kt[DefaultInfo].files_to_run,
        ])
        outputs.append(kt_srcjar)

    cmd_args = [
        "-c",
        _CODEGEN_SCRIPT,
        ctx.executable._protoc.path,
        ctx.executable.grpc_java.path if with_grpc else "",
        ctx.executable.grpc_kt.path if with_grpc else "",
        java_srcjar.path,
        kt_srcjar.path if with_grpc else "",
        proto_import_root,
    ] + wkt_roots + ["--"] + [f.path for f in proto_files]

    ctx.actions.run(
        mnemonic = "JvmGrpcKotlinProto" if with_grpc else "JvmJavaProto",
        progress_message = ("Generating Java + gRPC Kotlin protos for %{label}" if with_grpc else "Generating Java protos for %{label}"),
        executable = py_exe,
        arguments = cmd_args,
        inputs = depset(proto_files + ctx.files._wkt_protos),
        tools = tools,
        outputs = outputs,
    )

    if with_grpc:
        return [
            DefaultInfo(files = depset(outputs)),
            OutputGroupInfo(
                java_srcjar = depset([java_srcjar]),
                kt_srcjar = depset([kt_srcjar]),
            ),
        ]
    return [DefaultInfo(files = depset(outputs))]

_jvm_proto_codegen = rule(
    implementation = _jvm_proto_codegen_impl,
    attrs = {
        "srcs": attr.label_list(allow_files = [".proto"], mandatory = True),
        "import_root": attr.string(default = ""),
        "grpc": attr.bool(default = False),
        "grpc_java": attr.label(executable = True, cfg = "exec"),
        "grpc_kt": attr.label(executable = True, cfg = "exec"),
        "_protoc": attr.label(
            default = Label("//bazel/rules:protoc"),
            executable = True,
            cfg = "exec",
        ),
        "_wkt_protos": attr.label(
            default = Label("@protobuf//:well_known_type_protos"),
            allow_files = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)

def jvm_proto_library(name, srcs, import_root = "", visibility = None):
    """Generates and compiles plain Java Protobuf messages without gRPC dependencies."""
    gen = name + "_gen"
    _jvm_proto_codegen(
        name = gen,
        srcs = srcs,
        import_root = import_root,
    )
    java_library(
        name = name,
        srcs = [":" + gen],
        javacopts = ["-Xlint:none"],
        exports = ["@android_maven//:com_google_protobuf_protobuf_java"],
        visibility = visibility,
        deps = ["@android_maven//:com_google_protobuf_protobuf_java"],
    )

def jvm_grpc_kotlin_proto_library(name, srcs, import_root = "", deps = [], exports = [], visibility = None):
    """Generates and compiles Java Protobuf + gRPC Java + gRPC Kotlin stubs into a single target."""
    gen = name + "_gen"
    java_src = name + "_java_srcjar"
    kt_src = name + "_kt_srcjar"
    java_lib = name + "_java"

    _jvm_proto_codegen(
        name = gen,
        srcs = srcs,
        import_root = import_root,
        grpc = True,
        grpc_java = Label("//bazel/toolchains/grpc:protoc_gen_grpc_java"),
        grpc_kt = Label("//bazel/toolchains/grpc:protoc_gen_grpc_kotlin"),
    )
    native.filegroup(name = java_src, srcs = [":" + gen], output_group = "java_srcjar")
    native.filegroup(name = kt_src, srcs = [":" + gen], output_group = "kt_srcjar")

    java_library(
        name = java_lib,
        srcs = [":" + java_src],
        javacopts = ["-Xlint:none"],
        deps = [
            "@android_maven//:com_google_guava_guava",
            "@android_maven//:com_google_protobuf_protobuf_java",
            "@android_maven//:io_grpc_grpc_api",
            "@android_maven//:io_grpc_grpc_protobuf",
            "@android_maven//:io_grpc_grpc_stub",
            "@android_maven//:javax_annotation_javax_annotation_api",
        ] + deps,
    )

    kt_jvm_library(
        name = name,
        srcs = [":" + kt_src],
        kotlinc_opts = "//bazel/toolchains/kotlin:generated_kotlinc_options",
        exports = [
            ":" + java_lib,
            "@android_maven//:com_google_protobuf_protobuf_java",
            "@android_maven//:io_grpc_grpc_api",
            "@android_maven//:io_grpc_grpc_kotlin_stub",
            "@android_maven//:io_grpc_grpc_protobuf",
            "@android_maven//:io_grpc_grpc_stub",
            "@android_maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core",
        ] + exports,
        visibility = visibility,
        deps = [
            ":" + java_lib,
            "@android_maven//:com_google_protobuf_protobuf_java",
            "@android_maven//:io_grpc_grpc_api",
            "@android_maven//:io_grpc_grpc_kotlin_stub",
            "@android_maven//:io_grpc_grpc_protobuf",
            "@android_maven//:io_grpc_grpc_stub",
            "@android_maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core",
        ] + deps,
    )
