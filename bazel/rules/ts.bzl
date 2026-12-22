"""TypeScript Protobuf codegen rule backed by @protobuf//:protoc and @protobuf-ts/plugin."""

load("@bazel_lib//lib:copy_file.bzl", "copy_file")
load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _ts_proto_library_impl(ctx):
    out_files = ctx.outputs.outs
    out_dir = ctx.bin_dir.path + ("/" + ctx.label.package if ctx.label.package else "") + "/" + ctx.label.name
    import_root = ctx.attr.import_root or ctx.label.package
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)
    py3 = resolve_exec_py3(ctx)

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("--protoc", ctx.executable._protoc)
    args.add("--plugin", ctx.executable._protoc_gen_ts)
    args.add("--out-dir", out_dir)
    args.add("--import-root", import_root)
    args.add_all(wkt_roots, before_each = "--include")
    args.add_all(ctx.attr.ts_opts, before_each = "--ts-opt")
    args.add_all(ctx.files.srcs)

    ctx.actions.run(
        mnemonic = "TsProtoGen",
        progress_message = "Generating TypeScript protos for %{label}",
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = [ctx.file._script] + ctx.files.srcs + ctx.files._wkt_protos),
        tools = [
            py3.files,
            ctx.attr._protoc[DefaultInfo].files_to_run,
            ctx.attr._protoc_gen_ts[DefaultInfo].files_to_run,
        ],
        env = {"BAZEL_BINDIR": "."},
        outputs = out_files,
    )
    return [DefaultInfo(files = depset(out_files))]

ts_proto_library = rule(
    implementation = _ts_proto_library_impl,
    attrs = PROTOC_COMMON_ATTRS | EXEC_PYTHON_ATTR | {
        "srcs": attr.label_list(allow_files = [".proto"], mandatory = True),
        "outs": attr.output_list(mandatory = True),
        "import_root": attr.string(default = ""),
        "_script": attr.label(
            default = Label("//bazel/rules:ts_proto_codegen.py"),
            allow_single_file = True,
        ),
        "_protoc_gen_ts": attr.label(
            default = Label("//tools/ts-proto:protoc_gen_ts"),
            executable = True,
            cfg = "exec",
        ),
        "ts_opts": attr.string_list(
            default = [
                "client_generic",
                "eslint_disable",
                "long_type_number",
                "optimize_code_size",
                "ts_nocheck",
            ],
        ),
    },
)

def stage_ts_proto_files(name, prefix, files_by_dest, **kwargs):
    """Copy generated TS proto files into package-relative destination paths.

    Args:
        name: filegroup name aggregating all staged files.
        prefix: output subdirectory prefix inside the current package (e.g. "gen").
        files_by_dest: dict mapping destination relative path (under prefix) to source label.
        **kwargs: forwarded to copy_file and filegroup (e.g. testonly, visibility).
    """
    outs = []
    for dest_rel, src in files_by_dest.items():
        target_name = "_%s_%s" % (name, dest_rel.replace("/", "_").replace(".", "_"))
        out = "%s/%s" % (prefix, dest_rel)
        copy_file(
            name = target_name,
            src = src,
            out = out,
            visibility = ["//visibility:private"],
            testonly = kwargs.get("testonly", False),
        )
        outs.append(out)
    native.filegroup(
        name = name,
        srcs = outs,
        **kwargs,
    )
