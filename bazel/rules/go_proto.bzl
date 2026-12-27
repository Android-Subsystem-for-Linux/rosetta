"""Starlark rule generating Go protobuf sources via pinned protoc."""

load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")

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
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)

    args = ctx.actions.args()
    args.add("-I" + ctx.attr.import_root)
    for root in wkt_roots:
        args.add("-I" + root)
    args.add("--plugin=protoc-gen-go=" + ctx.executable._protoc_gen_go.path)
    args.add("--go_out=" + out_root)
    go_opts = ["paths=source_relative"]
    if ctx.attr.api_level:
        go_opts.append("default_api_level=" + ctx.attr.api_level)
    args.add("--go_opt=" + ",".join(go_opts))

    tools = [ctx.attr._protoc_gen_go[DefaultInfo].files_to_run]
    if ctx.attr.grpc:
        args.add("--plugin=protoc-gen-go-grpc=" + ctx.executable._protoc_gen_go_grpc.path)
        args.add("--go-grpc_out=" + out_root)
        grpc_opts = ["paths=source_relative"]
        if not ctx.attr.require_unimplemented_servers:
            grpc_opts.append("require_unimplemented_servers=false")
        args.add("--go-grpc_opt=" + ",".join(grpc_opts))
        tools.append(ctx.attr._protoc_gen_go_grpc[DefaultInfo].files_to_run)
    args.add_all([f.path for f in proto_files])

    ctx.actions.run(
        executable = ctx.executable._protoc,
        arguments = [args],
        inputs = depset(direct = proto_files + ctx.files._wkt_protos),
        tools = tools,
        outputs = outs,
        mnemonic = "ProtocGenGo",
        progress_message = "Generating Go protobuf sources via protoc",
    )
    return [DefaultInfo(files = depset(outs))]

go_proto_gen = rule(
    implementation = _go_proto_gen_impl,
    attrs = dict(
        PROTOC_COMMON_ATTRS,
        protos = attr.label_list(mandatory = True, allow_files = True),
        import_root = attr.string(mandatory = True),
        outs = attr.output_list(mandatory = True),
        api_level = attr.string(default = ""),
        grpc = attr.bool(default = False),
        require_unimplemented_servers = attr.bool(default = True),
        _protoc_gen_go = attr.label(
            default = Label("//bazel/rules:protoc_gen_go_tool"),
            executable = True,
            cfg = "exec",
        ),
        _protoc_gen_go_grpc = attr.label(
            default = Label("//bazel/rules:protoc_gen_go_grpc_tool"),
            executable = True,
            cfg = "exec",
        ),
    ),
)
