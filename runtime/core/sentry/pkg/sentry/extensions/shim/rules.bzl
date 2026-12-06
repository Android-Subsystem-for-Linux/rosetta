"""Execution-platform-aware Go ABI code generation rule for /dev/shim."""

def _shim_abi_go_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    go_sdk = ctx.toolchains["@io_bazel_rules_go//go:toolchain"].sdk
    gofmt_files = [f for f in go_sdk.tools.to_list() if f.basename in ("gofmt", "gofmt.exe")]
    if not gofmt_files:
        fail("Go SDK toolchain missing gofmt binary")
    gofmt = gofmt_files[0]

    ctx.actions.run(
        executable = ctx.executable._generator,
        arguments = ["go", out.path],
        env = {"GOFMT": gofmt.path},
        tools = [gofmt],
        outputs = [out],
        mnemonic = "ShimAbiGo",
        progress_message = "Generating /dev/shim Go ABI definitions",
    )
    return [DefaultInfo(files = depset([out]))]

shim_abi_go = rule(
    implementation = _shim_abi_go_impl,
    attrs = {
        "out": attr.string(mandatory = True),
        "_generator": attr.label(
            default = Label("//tools/xta64-bindings"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@io_bazel_rules_go//go:toolchain"],
)
