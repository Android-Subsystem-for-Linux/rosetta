"""Packs a TreeArtifact directory of generated .kt/.java sources into a deterministic .srcjar."""

load(":transitions.bzl", "ensure_android_arm64_transition")

def _dir_to_srcjar_impl(ctx):
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    files = ctx.files.src_dir
    if len(files) != 1:
        fail("dir_to_srcjar {} expected 1 directory from src_dir, got {}".format(ctx.label, len(files)))
    src_dir = files[0]

    script = """
import os, sys, zipfile

src_dir, out_jar = sys.argv[1:3]
entries = []
for root, _, files in os.walk(src_dir):
    for fn in files:
        if fn.endswith((".kt", ".java")):
            full = os.path.join(root, fn)
            rel = os.path.relpath(full, src_dir).replace(os.sep, "/")
            entries.append((rel, full))
entries.sort()
with zipfile.ZipFile(out_jar, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    for rel, full in entries:
        zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
        with open(full, "rb") as f:
            zf.writestr(zi, f.read())
"""
    ctx.actions.run(
        mnemonic = "DirToSrcjar",
        progress_message = "Packing generated sources into %{output}",
        executable = py_exe,
        arguments = ["-c", script, src_dir.path, out_srcjar.path],
        inputs = [src_dir],
        outputs = [out_srcjar],
    )
    return [DefaultInfo(files = depset([out_srcjar]))]

dir_to_srcjar = rule(
    implementation = _dir_to_srcjar_impl,
    attrs = {
        "src_dir": attr.label(
            allow_files = True,
            cfg = ensure_android_arm64_transition,
            mandatory = True,
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
