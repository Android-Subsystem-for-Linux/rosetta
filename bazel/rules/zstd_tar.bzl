"""Deterministic POSIX ustar .tar.zst packer rule using exec Python + @zstd//:zstd_cli."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _zstd_tar_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    out_file = ctx.actions.declare_file(ctx.attr.out)
    zstd_cli = ctx.executable._zstd_cli

    entries = []
    inputs = [ctx.file._script, ctx.file._pack_tar]
    for target, name in sorted(ctx.attr.files.items(), key = lambda kv: kv[1]):
        files = target.files.to_list()
        if len(files) != 1:
            fail("zstd_tar files key %s must produce exactly 1 file, got %d" % (target.label, len(files)))
        f = files[0]
        inputs.append(f)
        entries.append((name, f.path))

    args = [
        ctx.file._script.path,
        "--output",
        out_file.path,
        "--zstd",
        zstd_cli.path,
        "--level",
        str(ctx.attr.level),
        "--long-log",
        str(ctx.attr.long_log),
    ]
    for name, path in entries:
        args.extend(["--file", "%s=%s" % (name, path)])

    ctx.actions.run(
        mnemonic = "ZstdTar",
        progress_message = "Packing %s (%d files, L%d --long=%d)" % (
            out_file.basename,
            len(entries),
            ctx.attr.level,
            ctx.attr.long_log,
        ),
        executable = py3.executable,
        arguments = args,
        env = {"PYTHONPATH": "."},
        inputs = inputs,
        tools = [py3.files, zstd_cli],
        outputs = [out_file],
    )
    return [DefaultInfo(files = depset([out_file]))]

zstd_tar = rule(
    implementation = _zstd_tar_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        files = attr.label_keyed_string_dict(
            mandatory = True,
            allow_files = True,
        ),
        out = attr.string(mandatory = True),
        level = attr.int(default = 19),
        long_log = attr.int(default = 25),
        _script = attr.label(
            default = Label("//bazel/rules:pack_zstd_tar.py"),
            allow_single_file = True,
        ),
        _pack_tar = attr.label(
            default = Label("//bazel/rules:pack_tar.py"),
            allow_single_file = True,
        ),
        _zstd_cli = attr.label(
            default = Label("@zstd//:zstd_cli"),
            executable = True,
            cfg = "exec",
        ),
    ),
)
