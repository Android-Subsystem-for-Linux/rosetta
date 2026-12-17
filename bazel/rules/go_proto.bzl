"""Starlark rule generating Go protobuf & gRPC sources via pinned protoc."""

def _go_proto_gen_impl(ctx):
    outs = ctx.outputs.outs
    if not outs:
        fail("go_proto_gen requires at least one entry in outs")

    # Derive the package output root by stripping the first declared relative path.
    first_rel = outs[0].short_path[len(ctx.label.package) + 1:] if ctx.label.package else outs[0].short_path
    first_path = outs[0].path
    if not first_path.endswith("/" + first_rel):
        fail("Unexpected declared output path {} for relative {}".format(first_path, first_rel))
    out_root = first_path[:-len("/" + first_rel)]

    proto_files = [f for f in ctx.files.protos if f.extension == "proto"]
    wkt_roots = []
    seen = {}
    for f in ctx.files._wkt_protos:
        idx = f.path.find("/google/protobuf/")
        if idx > 0:
            root = f.path[:idx]
            if root not in seen:
                seen[root] = True
                wkt_roots.append(root)

    args = ctx.actions.args()
    args.add("-I" + ctx.attr.import_root)
    for root in wkt_roots:
        args.add("-I" + root)
    args.add("--plugin=protoc-gen-go=" + ctx.executable._protoc_gen_go.path)
    args.add("--plugin=protoc-gen-go-grpc=" + ctx.executable._protoc_gen_go_grpc.path)
    args.add("--go_out=" + out_root)
    args.add("--go_opt=paths=source_relative")
    args.add("--go-grpc_out=" + out_root)
    args.add("--go-grpc_opt=paths=source_relative")
    args.add_all([f.path for f in proto_files])

    ctx.actions.run(
        executable = ctx.executable._protoc,
        arguments = [args],
        inputs = depset(direct = proto_files + ctx.files._wkt_protos),
        tools = [
            ctx.attr._protoc_gen_go[DefaultInfo].files_to_run,
            ctx.attr._protoc_gen_go_grpc[DefaultInfo].files_to_run,
        ],
        outputs = outs,
        mnemonic = "ProtocGenGo",
        progress_message = "Generating Go protobuf/gRPC sources via protoc",
    )
    return [DefaultInfo(files = depset(outs))]

go_proto_gen = rule(
    implementation = _go_proto_gen_impl,
    attrs = {
        "protos": attr.label_list(mandatory = True, allow_files = True),
        "import_root": attr.string(mandatory = True),
        "outs": attr.output_list(mandatory = True),
        "_protoc": attr.label(
            default = Label("//bazel/rules:protoc"),
            executable = True,
            cfg = "exec",
        ),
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
        "_wkt_protos": attr.label(
            default = Label("@protobuf//:well_known_type_protos"),
            allow_files = True,
        ),
    },
)
