"""Packs a TreeArtifact directory of generated .kt/.java sources into a deterministic .srcjar."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")
load(":transitions.bzl", "ensure_android_arm64_transition")

def _dir_to_srcjar_impl(ctx):
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")
    py3 = resolve_exec_py3(ctx)
    files = ctx.files.src_dir
    if len(files) != 1:
        fail("dir_to_srcjar {} expected 1 directory from src_dir, got {}".format(ctx.label, len(files)))
    src_dir = files[0]

    ctx.actions.run(
        mnemonic = "DirToSrcjar",
        progress_message = "Packing generated sources into %{output}",
        executable = py3.executable,
        arguments = [ctx.file._pack_zip.path, src_dir.path, out_srcjar.path, ".kt", ".java"],
        inputs = [ctx.file._pack_zip, src_dir],
        tools = [py3.files],
        outputs = [out_srcjar],
    )
    return [DefaultInfo(files = depset([out_srcjar]))]

dir_to_srcjar = rule(
    implementation = _dir_to_srcjar_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        src_dir = attr.label(
            allow_files = True,
            cfg = ensure_android_arm64_transition,
            mandatory = True,
        ),
        _pack_zip = attr.label(
            default = Label("//bazel/rules:pack_zip.py"),
            allow_single_file = True,
        ),
        _allowlist_function_transition = attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    ),
)
