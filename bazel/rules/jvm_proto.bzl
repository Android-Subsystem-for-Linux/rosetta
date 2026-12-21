"""Single-source Protobuf Java + gRPC Java + gRPC Kotlin library rule using //bazel/rules:protoc."""

load("@rules_java//java:defs.bzl", "java_library")
load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")
load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _jvm_proto_codegen_impl(ctx):
    with_grpc = ctx.attr.grpc
    java_srcjar = ctx.actions.declare_file(ctx.attr.name + "_java.srcjar")
    kt_srcjar = ctx.actions.declare_file(ctx.attr.name + "_kt.srcjar") if with_grpc else None

    proto_files = ctx.files.srcs
    proto_import_root = ctx.attr.import_root or ctx.label.package
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)

    py3 = resolve_exec_py3(ctx)
    tools = [ctx.attr._protoc[DefaultInfo].files_to_run, py3.files]
    outputs = [java_srcjar]
    if with_grpc:
        tools.extend([
            ctx.attr.grpc_java[DefaultInfo].files_to_run,
            ctx.attr.grpc_kt[DefaultInfo].files_to_run,
        ])
        outputs.append(kt_srcjar)

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("--protoc", ctx.executable._protoc)
    args.add("--java-out", java_srcjar)
    if with_grpc:
        args.add("--grpc-java", ctx.executable.grpc_java)
        args.add("--grpc-kt", ctx.executable.grpc_kt)
        args.add("--kt-out", kt_srcjar)
    args.add("--include", proto_import_root)
    args.add_all(wkt_roots, before_each = "--include")
    args.add("--")
    args.add_all(proto_files)

    ctx.actions.run(
        mnemonic = "JvmGrpcKotlinProto" if with_grpc else "JvmJavaProto",
        progress_message = ("Generating Java + gRPC Kotlin protos for %{label}" if with_grpc else "Generating Java protos for %{label}"),
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            [ctx.file._script, ctx.file._pack_zip] +
            proto_files +
            ctx.files.import_protos +
            ctx.files._wkt_protos,
        ),
        tools = tools,
        outputs = outputs,
        env = {"PYTHONPATH": "."},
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
    attrs = EXEC_PYTHON_ATTR | PROTOC_COMMON_ATTRS | {
        "srcs": attr.label_list(allow_files = [".proto"], mandatory = True),
        "import_protos": attr.label_list(allow_files = [".proto"]),
        "import_root": attr.string(default = ""),
        "grpc": attr.bool(default = False),
        "grpc_java": attr.label(executable = True, cfg = "exec"),
        "grpc_kt": attr.label(executable = True, cfg = "exec"),
        "_script": attr.label(
            default = Label("//bazel/rules:jvm_proto_codegen.py"),
            allow_single_file = True,
        ),
        "_pack_zip": attr.label(
            default = Label("//bazel/rules:pack_zip.py"),
            allow_single_file = True,
        ),
    },
)

def jvm_proto_library(name, srcs, import_root = "", testonly = False, visibility = None):
    """Generates and compiles plain Java Protobuf messages without gRPC dependencies."""
    gen = name + "_gen"
    _jvm_proto_codegen(
        name = gen,
        srcs = srcs,
        import_root = import_root,
        testonly = testonly,
    )
    java_library(
        name = name,
        srcs = [":" + gen],
        javacopts = ["-Xlint:none"],
        testonly = testonly,
        exports = ["@android_maven//:com_google_protobuf_protobuf_java"],
        visibility = visibility,
        deps = ["@android_maven//:com_google_protobuf_protobuf_java"],
    )

def jvm_grpc_kotlin_proto_library(
        name,
        srcs,
        import_protos = [],
        import_root = "",
        deps = [],
        exports = [],
        testonly = False,
        visibility = None):
    """Generates and compiles Java Protobuf + gRPC Java + gRPC Kotlin stubs into a single target."""
    gen = name + "_gen"
    java_src = name + "_java_srcjar"
    kt_src = name + "_kt_srcjar"
    java_lib = name + "_java"

    _jvm_proto_codegen(
        name = gen,
        srcs = srcs,
        import_protos = import_protos,
        import_root = import_root,
        grpc = True,
        grpc_java = Label("//bazel/toolchains/grpc:protoc_gen_grpc_java"),
        grpc_kt = Label("//bazel/toolchains/grpc:protoc_gen_grpc_kotlin"),
        testonly = testonly,
    )
    native.filegroup(name = java_src, srcs = [":" + gen], output_group = "java_srcjar", testonly = testonly)
    native.filegroup(name = kt_src, srcs = [":" + gen], output_group = "kt_srcjar", testonly = testonly)

    java_library(
        name = java_lib,
        srcs = [":" + java_src],
        javacopts = ["-Xlint:none"],
        testonly = testonly,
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
        testonly = testonly,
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
