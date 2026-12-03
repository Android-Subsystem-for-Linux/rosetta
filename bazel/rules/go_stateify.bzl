"""Starlark rule generating gVisor *_state_autogen.go in the Bazel output tree."""

def _go_stateify_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    args = ctx.actions.args()
    args.add("-stateify", ctx.executable._go_stateify.path)
    args.add("-fullpkg", ctx.attr.fullpkg)
    args.add("-output", out.path)
    args.add("--")
    args.add_all(ctx.files.srcs)

    ctx.actions.run(
        executable = ctx.executable._runner,
        arguments = [args],
        inputs = ctx.files.srcs,
        tools = [ctx.attr._go_stateify[DefaultInfo].files_to_run],
        outputs = [out],
        mnemonic = "GoStateify",
        progress_message = "Generating gVisor stateify code for %s" % ctx.attr.fullpkg,
    )
    return [DefaultInfo(files = depset([out]))]

go_stateify = rule(
    implementation = _go_stateify_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = [".go"]),
        "fullpkg": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
        "_runner": attr.label(
            default = Label("//tools/stateify:stateify_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_go_stateify": attr.label(
            default = Label("//tools/stateify:go_stateify_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
