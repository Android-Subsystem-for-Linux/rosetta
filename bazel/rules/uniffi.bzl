"""Unified Bazel rule generating UniFFI Kotlin bindings from an unstripped Rust cdylib."""

def _uniffi_kotlin_bindings_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add(ctx.file.library)
    args.add(ctx.file.config)
    args.add_all([out_dir], expand_directories = False)

    ctx.actions.run(
        executable = ctx.executable._bindgen,
        arguments = [args],
        inputs = depset(direct = [ctx.file.library, ctx.file.config]),
        outputs = [out_dir],
        mnemonic = "UniFFIKotlinBindings",
        progress_message = "Generating UniFFI Kotlin bindings %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out_dir]))]

uniffi_kotlin_bindings = rule(
    implementation = _uniffi_kotlin_bindings_impl,
    attrs = {
        "library": attr.label(mandatory = True, allow_single_file = True),
        "config": attr.label(mandatory = True, allow_single_file = True),
        "_bindgen": attr.label(
            default = Label("//tools/uniffi-bindgen:uniffi-bindgen-local"),
            executable = True,
            cfg = "exec",
        ),
    },
)
