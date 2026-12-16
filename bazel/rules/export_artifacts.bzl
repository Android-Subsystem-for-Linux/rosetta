"""Generic `bazel run` rule exporting built artifacts into a fixed workspace directory."""

def _shell_quote(value):
    return "'" + value.replace("'", "'\"'\"'") + "'"

def _export_artifacts_impl(ctx):
    out_dir = ctx.attr.out_dir.strip("/")
    if not out_dir or ".." in out_dir.split("/"):
        fail("out_dir must be a safe workspace-relative path, got: %s" % ctx.attr.out_dir)

    lines = [
        "#!/usr/bin/env bash",
        "set -euo pipefail",
        'if [ -z "${BUILD_WORKSPACE_DIRECTORY:-}" ]; then',
        '  echo "error: run this target with `bazel run`" >&2',
        "  exit 1",
        "fi",
        'if [ -n "${RUNFILES_DIR:-}" ] && [ -d "${RUNFILES_DIR}/_main" ]; then',
        '  RF_ROOT="${RUNFILES_DIR}"',
        'elif [ -d "${BASH_SOURCE[0]}.runfiles/_main" ]; then',
        '  RF_ROOT="${BASH_SOURCE[0]}.runfiles"',
        "else",
        '  RF_ROOT="$(dirname "$PWD")"',
        "fi",
        'DEST_ROOT="${BUILD_WORKSPACE_DIRECTORY}/' + out_dir + '"',
    ]

    runfile_inputs = []
    for target, rel_dest in ctx.attr.artifacts.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("export_artifacts target %s must produce exactly 1 file, got %d" % (target.label, len(files)))
        f = files[0]
        runfile_inputs.append(f)
        rf_rel = f.short_path[3:] if f.short_path.startswith("../") else "_main/" + f.short_path
        clean_dest = rel_dest.lstrip("/")
        if not clean_dest or ".." in clean_dest.split("/"):
            fail("artifact dest path must be safe and relative, got: %s" % rel_dest)
        lines.extend([
            "src=${RF_ROOT}/" + _shell_quote(rf_rel),
            "dst=${DEST_ROOT}/" + _shell_quote(clean_dest),
            'mkdir -p "$(dirname "$dst")"',
            'rm -f "$dst"',
            'if ! cp -cL "$src" "$dst" 2>/dev/null; then',
            '  cp -L "$src" "$dst"',
            "fi",
            'chmod u+w "$dst"',
            'printf "Exported -> %s\\n" "$dst"',
        ])

    script = ctx.actions.declare_file(ctx.attr.name + ".sh")
    ctx.actions.write(script, "\n".join(lines) + "\n", is_executable = True)
    return [DefaultInfo(
        executable = script,
        runfiles = ctx.runfiles(files = runfile_inputs),
    )]

export_artifacts = rule(
    implementation = _export_artifacts_impl,
    executable = True,
    attrs = {
        "artifacts": attr.label_keyed_string_dict(
            allow_files = True,
            mandatory = True,
        ),
        "out_dir": attr.string(default = "build/outputs"),
    },
)

def _exposed_files_impl(ctx):
    prefix = ctx.attr.prefix or ctx.label.name
    outs = []
    for src in ctx.files.srcs:
        rel = src.short_path
        if rel.startswith("../"):
            parts = rel.split("/", 2)
            rel = parts[2] if len(parts) == 3 else src.basename
        out = ctx.actions.declare_file(prefix + "/" + rel)
        ctx.actions.symlink(output = out, target_file = src)
        outs.append(out)
    return [DefaultInfo(files = depset(outs))]

exposed_files = rule(
    implementation = _exposed_files_impl,
    attrs = {
        "prefix": attr.string(default = ""),
        "srcs": attr.label_list(
            allow_files = True,
            mandatory = True,
        ),
    },
)
