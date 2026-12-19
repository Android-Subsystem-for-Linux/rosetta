"""Shared Starlark helpers for lint and formatting test/runnable rules."""

def to_runfiles_path(short_path):
    """Converts a Bazel `File.short_path` to its runfiles-root-relative path."""
    if short_path.startswith("../"):
        return short_path[3:]
    return "_main/" + short_path

def dedupe(items):
    """Returns `items` with duplicates removed while preserving first-seen order."""
    seen = {}
    out = []
    for item in items:
        if item not in seen:
            seen[item] = True
            out.append(item)
    return out

def write_runfiles_python_wrapper(ctx, py3, script, arg_lines, pass_through = False):
    """Declares and writes a bash wrapper that resolves `RUNFILES_DIR` and execs a Python script."""
    wrapper = ctx.actions.declare_file(ctx.label.name + ".sh")
    if py3.is_hermetic:
        py_expr = '"$RUNFILES_DIR/{}"'.format(to_runfiles_path(py3.interpreter.short_path))
    else:
        py_expr = '"{}"'.format(py3.executable)
    cmd_lines = ['exec {py_expr} "$RUNFILES_DIR/{script}"'.format(
        py_expr = py_expr,
        script = to_runfiles_path(script.short_path),
    )]
    cmd_lines.extend(arg_lines)
    if pass_through:
        cmd_lines.append('"$@"')
    exec_block = " \\\n    ".join(cmd_lines)
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = """#!/usr/bin/env bash
set -euo pipefail
if [ -n "${{TEST_SRCDIR:-}}" ] && [ -d "${{TEST_SRCDIR}}" ]; then
    RUNFILES_DIR="${{TEST_SRCDIR}}"
elif [ -d "${{BASH_SOURCE[0]}}.runfiles" ]; then
    RUNFILES_DIR="${{BASH_SOURCE[0]}}.runfiles"
else
    RUNFILES_DIR="${{RUNFILES_DIR:-$PWD}}"
fi
export RUNFILES_DIR
{exec_block}
""".format(exec_block = exec_block),
    )
    return wrapper
