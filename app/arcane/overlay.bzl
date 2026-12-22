"""Stage generated TypeScript sources into a directory tree overlaid into frontend builds."""

load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_OVERLAY_PY = """import os, shutil, sys
out_dir = sys.argv[1]
manifest = sys.argv[2]
if os.path.exists(out_dir):
    shutil.rmtree(out_dir)
os.makedirs(out_dir, exist_ok=True)
with open(manifest, "r", encoding="utf-8") as f:
    for line in f:
        if not line.strip():
            continue
        src, rel = line.rstrip("\\n").split("\\t", 1)
        dst = os.path.join(out_dir, rel)
        if os.path.isdir(src):
            shutil.copytree(src, dst, dirs_exist_ok=True)
        else:
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(src, dst)
"""

def _frontend_overlay_dir_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")
    lines = []
    src_prefix = ctx.attr.src_prefix.rstrip("/")
    gen_prefix = ctx.attr.gen_prefix.rstrip("/")
    for f in ctx.files.srcs:
        lines.append("{}\t{}/{}".format(f.path, src_prefix, f.basename))
    for f in ctx.files.proto_files:
        rel = f.short_path

        # Strip "<pkg>/<target>/" from ts_proto_library outputs.
        owner_prefix = (f.owner.package + "/" if f.owner.package else "") + f.owner.name + "/"
        if rel.startswith(owner_prefix):
            rel = rel[len(owner_prefix):]
        lines.append("{}\t{}/{}".format(f.path, gen_prefix, rel))
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    py3 = resolve_exec_py3(ctx)
    args = ctx.actions.args()
    args.add("-c", _OVERLAY_PY)
    args.add_all([out_dir], expand_directories = False)
    args.add(manifest)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = ctx.files.srcs + ctx.files.proto_files + [manifest]),
        tools = [py3.files],
        outputs = [out_dir],
        mnemonic = "FrontendOverlayDir",
        progress_message = "Staging frontend TypeScript overlay %{label}",
    )
    return [DefaultInfo(files = depset([out_dir]))]

frontend_overlay_dir = rule(
    implementation = _frontend_overlay_dir_impl,
    attrs = EXEC_PYTHON_ATTR | {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "proto_files": attr.label_list(mandatory = True, allow_files = True),
        "src_prefix": attr.string(mandatory = True),
        "gen_prefix": attr.string(mandatory = True),
    },
)
