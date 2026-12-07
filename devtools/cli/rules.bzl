"""Build rules for devtools/cli (gVisor descriptor extraction, Python proto gen, revision, mypy)."""


def _gvisor_descriptor_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    ctx.actions.run(
        executable = py_exe,
        arguments = [ctx.file._script.path, ctx.file.src.path, out.path],
        inputs = [ctx.file._script, ctx.file.src],
        outputs = [out],
        mnemonic = "ExtractGvisorDescriptor",
        progress_message = "Extracting gVisor SandboxOptions FileDescriptorSet",
    )
    return [DefaultInfo(files = depset([out]))]


gvisor_descriptor = rule(
    implementation = _gvisor_descriptor_impl,
    attrs = {
        "src": attr.label(mandatory = True, allow_single_file = True),
        "out": attr.string(mandatory = True),
        "_script": attr.label(
            default = Label("//bazel/rules:extract_gvisor_descriptor.py"),
            allow_single_file = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)


def _devtools_revision_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    if not ctx.attr.stamped:
        ctx.actions.write(output = out, content = "dev\n")
        return [DefaultInfo(files = depset([out]))]

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    ctx.actions.run(
        executable = py_exe,
        arguments = [
            "-c",
            (
                "import sys; " +
                "lines = dict(l.strip().split(' ', 1) for l in open(sys.argv[1]) if ' ' in l); " +
                "open(sys.argv[2], 'w').write(lines.get('DEVTOOLS_REVISION', 'dev') + '\\n')"
            ),
            ctx.version_file.path,
            out.path,
        ],
        inputs = [ctx.version_file],
        outputs = [out],
        mnemonic = "DevtoolsRevision",
        progress_message = "Stamping devtools revision",
    )
    return [DefaultInfo(files = depset([out]))]


devtools_revision = rule(
    implementation = _devtools_revision_impl,
    attrs = {
        "out": attr.string(default = "devtools-revision.txt"),
        "stamped": attr.bool(default = False),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)


def _devtools_py_proto_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.attr.out_dir)
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    proto_dir = ctx.file.buf_yaml.dirname
    proto_files = [f for f in ctx.files.protos if f.extension == "proto"]

    wkt_roots = []
    seen = {}
    for f in ctx.files._wkt_protos:
        idx = f.path.find("/google/protobuf/")
        if idx > 0:
            root = f.path[:idx]
            if root not in seen:
                seen[root] = True
                wkt_roots.append(root)

    script = """
import os, subprocess, sys

protoc, binpb, out_dir = sys.argv[1:4]
rest = sys.argv[4:]
sep = rest.index("--")
includes = rest[:sep]
protos = rest[sep + 1:]

os.makedirs(out_dir, exist_ok=True)
cmd = [protoc]
for inc in includes:
    cmd.append("-I" + inc)
cmd.extend([
    "--descriptor_set_in=" + binpb,
    "--python_out=" + out_dir,
    "--pyi_out=" + out_dir,
])
cmd.extend(protos)
cmd.append("sandboxexec/proto/sandbox_options.proto")
subprocess.run(cmd, check=True)

for dirpath, _, filenames in os.walk(out_dir):
    if dirpath == out_dir:
        continue
    init_file = os.path.join(dirpath, "__init__.py")
    if not os.path.exists(init_file):
        with open(init_file, "wb") as f:
            f.write(b"")
"""
    cmd_args = [
        "-c",
        script,
        ctx.executable._protoc.path,
        ctx.file.binpb.path,
        out_dir.path,
        proto_dir,
    ] + wkt_roots + ["--"] + [f.path for f in proto_files]

    ctx.actions.run(
        executable = py_exe,
        arguments = cmd_args,
        inputs = depset(
            direct = proto_files + ctx.files._wkt_protos + [
                ctx.file.buf_yaml,
                ctx.file.binpb,
            ],
        ),
        tools = [ctx.attr._protoc[DefaultInfo].files_to_run],
        outputs = [out_dir],
        mnemonic = "ProtocGenPy",
        progress_message = "Generating devtools Python protos and .pyi stubs",
    )
    return [DefaultInfo(files = depset([out_dir]))]


devtools_py_proto = rule(
    implementation = _devtools_py_proto_impl,
    attrs = {
        "protos": attr.label_list(mandatory = True, allow_files = True),
        "buf_yaml": attr.label(mandatory = True, allow_single_file = True),
        "binpb": attr.label(mandatory = True, allow_single_file = True),
        "out_dir": attr.string(default = "build/generated/proto"),
        "_protoc": attr.label(
            default = Label("//bazel/rules:protoc"),
            executable = True,
            cfg = "exec",
        ),
        "_wkt_protos": attr.label(
            default = Label("@protobuf//:well_known_type_protos"),
            allow_files = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
