"""TypeScript Protobuf codegen rule backed by @protobuf//:protoc and @protobuf-ts/plugin."""

load("@bazel_lib//lib:copy_file.bzl", "copy_file")
load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")

def _ts_proto_library_impl(ctx):
    out_files = ctx.outputs.outs
    out_dir = ctx.bin_dir.path + ("/" + ctx.label.package if ctx.label.package else "") + "/" + ctx.label.name
    import_root = ctx.attr.import_root or ctx.label.package
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)
    coreutils = ctx.toolchains["@bazel_lib//lib:coreutils_toolchain_type"].coreutils_info

    args = ctx.actions.args()
    args.add(coreutils.bin)
    args.add(ctx.executable._protoc)
    args.add(ctx.executable._protoc_gen_ts)
    args.add(out_dir)
    args.add(import_root)
    args.add_all(wkt_roots, format_each = "-I%s")
    args.add_all(ctx.attr.ts_opts, format_each = "--ts_opt=%s")
    args.add("--")
    args.add_all(ctx.files.srcs)

    ctx.actions.run_shell(
        mnemonic = "TsProtoGen",
        progress_message = "Generating TypeScript protos for %{label}",
        command = """
set -eu
COREUTILS="$1"
PROTOC="$2"
PLUGIN="$3"
OUT="$4"
IMPORT_ROOT="$5"
shift 5
"$COREUTILS" mkdir -p "$OUT"
INC_ARGS=""
TS_ARGS=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --) shift; break ;;
        -I*) INC_ARGS="$INC_ARGS $1" ;;
        --ts_opt=*) TS_ARGS="$TS_ARGS $1" ;;
    esac
    shift
done
# shellcheck disable=SC2086
exec "$PROTOC" "-I$IMPORT_ROOT" $INC_ARGS "--plugin=protoc-gen-ts=$PLUGIN" $TS_ARGS "--ts_out=$OUT" "$@"
""",
        arguments = [args],
        inputs = depset(direct = ctx.files.srcs + ctx.files._wkt_protos),
        tools = [
            coreutils.bin,
            ctx.attr._protoc[DefaultInfo].files_to_run,
            ctx.attr._protoc_gen_ts[DefaultInfo].files_to_run,
        ],
        env = {"BAZEL_BINDIR": "."},
        outputs = out_files,
    )
    return [DefaultInfo(files = depset(out_files))]

ts_proto_library = rule(
    implementation = _ts_proto_library_impl,
    attrs = PROTOC_COMMON_ATTRS | {
        "srcs": attr.label_list(allow_files = [".proto"], mandatory = True),
        "outs": attr.output_list(mandatory = True),
        "import_root": attr.string(default = ""),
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
    toolchains = ["@bazel_lib//lib:coreutils_toolchain_type"],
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
