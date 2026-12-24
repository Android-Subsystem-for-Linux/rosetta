"""Bazel test rule running the AST-based Rust C FFI gate (`//tools/ffi-lint`)."""

def _rust_ffi_lint_test_impl(ctx):
    arg_lines = ["--allow-file=" + path for path in ctx.attr.allow_files]
    arg_lines.extend([f.short_path for f in ctx.files.srcs])
    argfile = ctx.actions.declare_file(ctx.label.name + ".args")
    ctx.actions.write(argfile, "\n".join(arg_lines) + "\n")

    runner = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        runner,
        '#!/usr/bin/env bash\nset -euo pipefail\nexec "%s" "@%s"\n' % (
            ctx.executable._tool.short_path,
            argfile.short_path,
        ),
        is_executable = True,
    )
    runfiles = ctx.runfiles(
        files = ctx.files.srcs + ctx.files.data + [argfile],
    ).merge(ctx.attr._tool[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = runner, runfiles = runfiles)]

rust_ffi_lint_test = rule(
    implementation = _rust_ffi_lint_test_impl,
    attrs = {
        "srcs": attr.label_list(
            allow_files = [".rs"],
            mandatory = True,
            doc = "Rust source targets checked for prohibited extern blocks.",
        ),
        "data": attr.label_list(
            allow_files = True,
            doc = "Additional files readable via `include_str!` inside `global_asm!`.",
        ),
        "allow_files": attr.string_list(
            doc = "Explicitly exempted repo-relative Rust source paths.",
        ),
        "_tool": attr.label(
            default = Label("//tools/ffi-lint"),
            executable = True,
            cfg = "exec",
        ),
    },
    test = True,
)
