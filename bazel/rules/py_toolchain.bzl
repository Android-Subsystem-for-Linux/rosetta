"""Helpers for resolving the registered host CPython toolchain across build and test rules."""

ExecPythonInfo = provider(
    doc = "Hermetic host CPython runtime resolved in the execution configuration.",
    fields = ["executable", "files", "interpreter", "is_hermetic"],
)

def resolve_py3(ctx):
    """Returns struct(executable, files, interpreter, is_hermetic) from @rules_python//python:toolchain_type."""
    rt = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime
    if rt.interpreter != None:
        return struct(
            executable = rt.interpreter,
            files = depset([rt.interpreter], transitive = [rt.files]),
            interpreter = rt.interpreter,
            is_hermetic = True,
        )
    return struct(
        executable = rt.interpreter_path,
        files = depset(),
        interpreter = None,
        is_hermetic = False,
    )

def _exec_python_runtime_impl(ctx):
    py3 = resolve_py3(ctx)
    return [
        ExecPythonInfo(
            executable = py3.executable,
            files = py3.files,
            interpreter = py3.interpreter,
            is_hermetic = py3.is_hermetic,
        ),
        DefaultInfo(files = py3.files),
    ]

exec_python_runtime = rule(
    implementation = _exec_python_runtime_impl,
    toolchains = ["@rules_python//python:toolchain_type"],
)

EXEC_PYTHON_ATTR = {
    "_exec_python": attr.label(
        default = Label("//bazel/rules:exec_python"),
        cfg = "exec",
        providers = [ExecPythonInfo],
    ),
}

def resolve_exec_py3(ctx):
    """Returns ExecPythonInfo(executable, files, interpreter, is_hermetic) for build actions."""
    return ctx.attr._exec_python[ExecPythonInfo]
