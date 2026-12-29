"""Rule to pack benchmark data files into a deterministic tar via a params file."""

def _pack_data_tar_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add(out)
    args.add_all(ctx.files.srcs)
    ctx.actions.run(
        executable = ctx.executable._packer,
        arguments = [args],
        inputs = ctx.files.srcs,
        outputs = [out],
        mnemonic = "PackBenchData",
        progress_message = "Packing %s (%d files)" % (out.basename, len(ctx.files.srcs)),
    )
    return [DefaultInfo(files = depset([out]))]

pack_data_tar = rule(
    implementation = _pack_data_tar_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "out": attr.string(mandatory = True),
        "_packer": attr.label(
            default = Label("//tests/bench/gpu/gfxbench:pack_data"),
            executable = True,
            cfg = "exec",
        ),
    },
)
