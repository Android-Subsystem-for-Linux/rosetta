"""Rule for compressing a single artifact into deterministic Zstd Seekable Format."""

def _zstd_seekable_impl(ctx):
    src = ctx.file.src
    out_name = ctx.attr.out if ctx.attr.out else src.basename + ".zst"
    out_file = ctx.actions.declare_file(out_name)

    args = ctx.actions.args()
    args.add("--input", src.path)
    args.add("--output", out_file.path)
    args.add("--frame-size", str(ctx.attr.frame_size))
    args.add("--level", str(ctx.attr.level))

    ctx.actions.run(
        executable = ctx.executable._packer,
        arguments = [args],
        inputs = [src],
        outputs = [out_file],
        mnemonic = "ZstdSeekable",
        progress_message = "Compressing %s into seekable zstd (%d B frames, L%d)" % (
            src.basename,
            ctx.attr.frame_size,
            ctx.attr.level,
        ),
    )

    providers = [DefaultInfo(files = depset([out_file]))]
    if OutputGroupInfo in ctx.attr.src and hasattr(ctx.attr.src[OutputGroupInfo], "_validation"):
        providers.append(OutputGroupInfo(_validation = ctx.attr.src[OutputGroupInfo]._validation))
    return providers

zstd_seekable = rule(
    implementation = _zstd_seekable_impl,
    attrs = {
        "src": attr.label(mandatory = True, allow_single_file = True),
        "out": attr.string(default = ""),
        "frame_size": attr.int(default = 131072),
        "level": attr.int(default = 19),
        "_packer": attr.label(
            default = Label("//tools/zstd-seekable:zstd-seekable"),
            executable = True,
            cfg = "exec",
        ),
    },
)
