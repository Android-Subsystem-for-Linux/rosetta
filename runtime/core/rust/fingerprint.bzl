"""Generates SHIM_COMPILER_FINGERPRINT as a standalone rustc_env_files artifact."""

def _shim_fingerprint_env_impl(ctx):
    rust_tc = ctx.toolchains["@rules_rust//rust:toolchain_type"]
    out = ctx.actions.declare_file(ctx.label.name + ".env")
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest")

    lines = []
    for f in ctx.files.srcs:
        lines.append("F\t{}\t{}".format(f.short_path, f.path))
    for logical, target in ctx.attr.named_files.items():
        files = target[DefaultInfo].files.to_list()
        if len(files) != 1:
            fail("named_files entry '{}' expected 1 file, got {}".format(logical, len(files)))
        lines.append("F\t{}\t{}".format(logical, files[0].path))

    lines.append("M\tTARGET={}".format(rust_tc.target_triple.str))
    lines.append("M\tCOMPILATION_MODE={}".format(ctx.var.get("COMPILATION_MODE", "")))
    lines.append("M\tDEFAULT_EDITION={}".format(rust_tc.default_edition))
    lines.append("M\tFEATURES={}".format(",".join(sorted(ctx.attr.crate_features))))
    lines.append("M\tRUSTC_FLAGS={}".format(",".join(ctx.attr.rustc_flags)))

    ctx.actions.write(output = manifest, content = "\n".join(sorted(lines)) + "\n")

    inputs = depset(
        direct = [manifest, rust_tc.rustc] + ctx.files.srcs + [
            target[DefaultInfo].files.to_list()[0]
            for target in ctx.attr.named_files.values()
        ],
        transitive = [rust_tc.rustc_lib],
    )

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [manifest.path, rust_tc.rustc.path, out.path],
        inputs = inputs,
        outputs = [out],
        mnemonic = "ShimFingerprint",
        progress_message = "Computing SHIM_COMPILER_FINGERPRINT for %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out]))]

shim_fingerprint_env = rule(
    implementation = _shim_fingerprint_env_impl,
    attrs = {
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "named_files": attr.string_keyed_label_dict(allow_files = True),
        "crate_features": attr.string_list(default = []),
        "rustc_flags": attr.string_list(default = []),
        "_tool": attr.label(
            default = Label("//runtime/core/rust:shim_fingerprint_gen"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_rust//rust:toolchain_type"],
)
