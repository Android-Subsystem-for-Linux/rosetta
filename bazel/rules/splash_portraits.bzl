"""Generates density-bucketed PNG drawables from a single high-resolution portrait."""

_DENSITIES = [
    ("xxxhdpi", 1152),
    ("xxhdpi", 864),
    ("xhdpi", 576),
    ("hdpi", 432),
    ("mdpi", 288),
    ("ldpi", 216),
]

def _splash_portraits_res_impl(ctx):
    outputs = []
    args = [ctx.file.portrait.path]
    for density, size in _DENSITIES:
        out = ctx.actions.declare_file(
            "%s/res/drawable-%s/%s" % (ctx.attr.name, density, ctx.attr.drawable_name),
        )
        outputs.append(out)
        args.append(str(size))
        args.append(out.path)

    ctx.actions.run(
        mnemonic = "SplashPortraits",
        progress_message = "Generating 6 density splash drawables for %{label}",
        executable = ctx.executable._tool,
        arguments = args,
        inputs = [ctx.file.portrait],
        outputs = outputs,
    )
    return [DefaultInfo(files = depset(outputs))]

splash_portraits_res = rule(
    implementation = _splash_portraits_res_impl,
    attrs = {
        "portrait": attr.label(allow_single_file = [".png"], mandatory = True),
        "drawable_name": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/splash-portraits:splash_portraits"),
            executable = True,
            cfg = "exec",
        ),
    },
)
