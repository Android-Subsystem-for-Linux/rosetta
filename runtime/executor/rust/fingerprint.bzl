"""Generates SHIM_COMPILER_FINGERPRINT as a standalone rustc_env_files artifact."""

# ExtraRustcFlagsInfo is only exported from rules_rust's private rustc.bzl.
# buildifier: disable=bzl-visibility
load("@rules_rust//rust/private:rustc.bzl", "ExtraRustcFlagsInfo")

def _shim_fingerprint_env_impl(ctx):
    rust_tc = ctx.toolchains["@rules_rust//rust:toolchain_type"]
    out = ctx.actions.declare_file(ctx.label.name + ".env")
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest")

    extra_flags = list(getattr(rust_tc, "extra_rustc_flags", []))
    extra_flags.extend(ctx.attr._extra_rustc_flags[ExtraRustcFlagsInfo].extra_rustc_flags)
    extra_flags.extend(ctx.attr._extra_rustc_flag[ExtraRustcFlagsInfo].extra_rustc_flags)

    lines = []
    for f in ctx.files.srcs:
        lines.append("F\t{}\t{}".format(f.short_path, f.path))
    for logical, target in ctx.attr.named_files.items():
        files = target[DefaultInfo].files.to_list()
        if len(files) != 1:
            fail("named_files entry '{}' expected 1 file, got {}".format(logical, len(files)))
        lines.append("F\t{}\t{}".format(logical, files[0].path))

    lines.append("M\tTARGET={}".format(rust_tc.target_triple.str))
    lines.append("M\tRUSTC_VERSION={}".format(rust_tc.version))
    lines.append("M\tRUSTC_CHANNEL={}".format(rust_tc.channel))
    lines.append("M\tRUSTC_ISO_DATE={}".format(rust_tc.iso_date))
    lines.append("M\tCOMPILATION_MODE={}".format(ctx.var.get("COMPILATION_MODE", "")))
    lines.append("M\tDEFAULT_EDITION={}".format(rust_tc.default_edition))
    lines.append("M\tFEATURES={}".format(",".join(sorted(ctx.attr.crate_features))))
    lines.append("M\tRUSTC_FLAGS={}".format(",".join(ctx.attr.rustc_flags)))
    lines.append("M\tEXTRA_RUSTC_FLAGS={}".format(",".join(extra_flags)))

    # Line sorting happens once inside fingerprint_gen.rs so standalone calls stay deterministic.
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    inputs = depset(
        direct = [manifest, ctx.file.cargo_lock] + ctx.files.srcs + [
            target[DefaultInfo].files.to_list()[0]
            for target in ctx.attr.named_files.values()
        ],
    )

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [manifest.path, ctx.file.cargo_lock.path, ctx.attr.root_package, out.path],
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
        "cargo_lock": attr.label(allow_single_file = True, mandatory = True),
        "root_package": attr.string(default = "shim"),
        "named_files": attr.string_keyed_label_dict(allow_files = True),
        "crate_features": attr.string_list(default = []),
        "rustc_flags": attr.string_list(default = []),
        "_extra_rustc_flags": attr.label(default = Label("@rules_rust//rust/settings:extra_rustc_flags")),
        "_extra_rustc_flag": attr.label(default = Label("@rules_rust//rust/settings:extra_rustc_flag")),
        "_tool": attr.label(
            default = Label("//runtime/executor/rust/build_tools:shim_fingerprint_gen"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_rust//rust:toolchain_type"],
)
