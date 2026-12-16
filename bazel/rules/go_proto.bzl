"""Starlark rule generating Go protobuf & gRPC sources via pinned Buf CLI."""

def _go_buf_proto_gen_impl(ctx):
    outs = ctx.outputs.outs
    if not outs:
        fail("go_buf_proto_gen requires at least one entry in outs")

    # Derive the package output root by stripping the first declared relative path.
    first_rel = outs[0].short_path[len(ctx.label.package) + 1:] if ctx.label.package else outs[0].short_path
    first_path = outs[0].path
    if not first_path.endswith("/" + first_rel):
        fail("Unexpected declared output path {} for relative {}".format(first_path, first_rel))
    out_root = first_path[:-len("/" + first_rel)]

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    buf_bin = ctx.toolchains["//bazel/toolchains/buf:toolchain_type"].binary
    proto_dir = ctx.file.buf_yaml.dirname
    proto_prefix = proto_dir + "/"
    proto_paths = [
        f.path[len(proto_prefix):]
        for f in ctx.files.protos
        if f.extension == "proto" and f.path.startswith(proto_prefix)
    ]

    ctx.actions.run(
        executable = py_exe,
        arguments = [
            ctx.file._script.path,
            buf_bin.path,
            ctx.executable._protoc_gen_go.path,
            ctx.executable._protoc_gen_go_grpc.path,
            proto_dir,
            out_root,
        ] + proto_paths,
        inputs = depset(
            direct = ctx.files.protos + [
                ctx.file._script,
                ctx.file.buf_yaml,
            ],
        ),
        tools = [
            buf_bin,
            ctx.attr._protoc_gen_go[DefaultInfo].files_to_run,
            ctx.attr._protoc_gen_go_grpc[DefaultInfo].files_to_run,
        ],
        outputs = outs,
        mnemonic = "BufGenGo",
        progress_message = "Generating Go protobuf/gRPC sources via buf",
    )
    return [DefaultInfo(files = depset(outs))]

go_buf_proto_gen = rule(
    implementation = _go_buf_proto_gen_impl,
    attrs = {
        "protos": attr.label_list(mandatory = True, allow_files = True),
        "buf_yaml": attr.label(mandatory = True, allow_single_file = True),
        "outs": attr.output_list(mandatory = True),
        "_protoc_gen_go": attr.label(
            default = Label("//bazel/rules:protoc_gen_go_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_protoc_gen_go_grpc": attr.label(
            default = Label("//bazel/rules:protoc_gen_go_grpc_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_script": attr.label(
            default = Label("//bazel/rules:run_buf_go.py"),
            allow_single_file = True,
        ),
    },
    toolchains = [
        "@rules_python//python:toolchain_type",
        "//bazel/toolchains/buf:toolchain_type",
    ],
)
