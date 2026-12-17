"""Generic execution-platform-aware Go ABI code generation rule."""

def _abi_go_bindings_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    go_sdk = ctx.toolchains["@io_bazel_rules_go//go:toolchain"].sdk
    gofmt_files = [f for f in go_sdk.tools.to_list() if f.basename in ("gofmt", "gofmt.exe")]
    if not gofmt_files:
        fail("Go SDK toolchain missing gofmt binary")
    gofmt = gofmt_files[0]

    args = ctx.actions.args()
    args.add_all(ctx.attr.args)
    args.add(out.path)

    ctx.actions.run(
        executable = ctx.executable.generator,
        arguments = [args],
        env = {"GOFMT": gofmt.path},
        tools = [gofmt],
        outputs = [out],
        mnemonic = "AbiGoBindings",
        progress_message = "Generating Go ABI definitions %{output}",
    )
    return [DefaultInfo(files = depset([out]))]

abi_go_bindings = rule(
    implementation = _abi_go_bindings_impl,
    attrs = {
        "out": attr.string(mandatory = True),
        "generator": attr.label(
            mandatory = True,
            executable = True,
            cfg = "exec",
        ),
        "args": attr.string_list(default = []),
    },
    toolchains = ["@io_bazel_rules_go//go:toolchain"],
)
