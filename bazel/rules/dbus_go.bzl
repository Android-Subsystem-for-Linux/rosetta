"""Generic Bazel rule generating typed godbus Go clients from Rust zbus interfaces via dbus-codegen-go."""

def _dbus_go_bindings_impl(ctx):
    xml = ctx.actions.declare_file(ctx.attr.name + ".xml")
    introspect_args = ctx.actions.args()
    introspect_args.add(xml.path)
    introspect_args.add_all(ctx.attr.interfaces)

    ctx.actions.run(
        executable = ctx.executable.introspector,
        arguments = [introspect_args],
        outputs = [xml],
        mnemonic = "DbusIntrospectXml",
        progress_message = "Exporting D-Bus introspection XML %{output}",
    )

    out = ctx.actions.declare_file(ctx.attr.out)
    gen_args = ctx.actions.args()
    gen_args.add("-client-only")
    gen_args.add("-camelize")
    gen_args.add("-package", ctx.attr.pkg)
    if ctx.attr.strip_prefix:
        gen_args.add("-prefix", ctx.attr.strip_prefix)
    gen_args.add("-output", out.path)
    gen_args.add(xml.path)

    ctx.actions.run(
        executable = ctx.executable._codegen,
        arguments = [gen_args],
        inputs = [xml],
        outputs = [out],
        mnemonic = "DbusGoBindings",
        progress_message = "Generating typed D-Bus Go client %{output}",
    )
    return [DefaultInfo(files = depset([out]))]

dbus_go_bindings = rule(
    implementation = _dbus_go_bindings_impl,
    attrs = {
        "introspector": attr.label(
            mandatory = True,
            executable = True,
            cfg = "exec",
        ),
        "interfaces": attr.string_list(default = []),
        "pkg": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
        "strip_prefix": attr.string(default = ""),
        "_codegen": attr.label(
            default = Label("//bazel/rules:dbus_codegen_go_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
