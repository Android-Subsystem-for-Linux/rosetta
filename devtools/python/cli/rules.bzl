"""Build rules for devtools/python/cli (gVisor descriptor extraction, Python proto gen, revision, mypy)."""

load("//bazel/rules:protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")
load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _gvisor_descriptor_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    py3 = resolve_exec_py3(ctx)
    ctx.actions.run(
        executable = py3.executable,
        arguments = [ctx.file._script.path, ctx.file.src.path, out.path],
        inputs = [ctx.file._script, ctx.file.src],
        tools = [py3.files],
        outputs = [out],
        mnemonic = "ExtractGvisorDescriptor",
        progress_message = "Extracting gVisor SandboxOptions FileDescriptorSet",
    )
    return [DefaultInfo(files = depset([out]))]

gvisor_descriptor = rule(
    implementation = _gvisor_descriptor_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        src = attr.label(mandatory = True, allow_single_file = True),
        out = attr.string(mandatory = True),
        _script = attr.label(
            default = Label("//bazel/rules:extract_gvisor_descriptor.py"),
            allow_single_file = True,
        ),
    ),
)

def _devtools_revision_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    if not ctx.attr.stamped:
        ctx.actions.write(output = out, content = "dev\n")
        return [DefaultInfo(files = depset([out]))]

    py3 = resolve_exec_py3(ctx)
    ctx.actions.run(
        executable = py3.executable,
        arguments = [
            ctx.file._script.path,
            ctx.version_file.path,
            "DEVTOOLS_REVISION",
            "dev",
            out.path,
        ],
        inputs = [ctx.file._script, ctx.version_file],
        tools = [py3.files],
        outputs = [out],
        mnemonic = "DevtoolsRevision",
        progress_message = "Stamping devtools revision",
    )
    return [DefaultInfo(files = depset([out]))]

devtools_revision = rule(
    implementation = _devtools_revision_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        out = attr.string(default = "devtools-revision.txt"),
        stamped = attr.bool(default = False),
        _script = attr.label(
            default = Label("//bazel/rules:extract_status_key.py"),
            allow_single_file = True,
        ),
    ),
)

def _devtools_py_proto_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.attr.out_dir)
    py3 = resolve_exec_py3(ctx)
    proto_files = [f for f in ctx.files.protos if f.extension == "proto"]
    plugin_roots = [f.dirname for f in ctx.files.plugin_roots]
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("--protoc", ctx.executable._protoc)
    args.add("--descriptor-set-in", ctx.file.binpb)
    args.add("--out-dir", out_dir.path)
    args.add("--include", ctx.attr.import_root)
    args.add_all(wkt_roots, before_each = "--include")
    args.add_all(plugin_roots, before_each = "--plugin-root")
    args.add("--")
    args.add_all(proto_files)
    args.add("sandboxexec/proto/sandbox_options.proto")

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [ctx.file._script, ctx.file.binpb] +
                     proto_files +
                     ctx.files._wkt_protos +
                     ctx.files.plugin_packages +
                     ctx.files.plugin_roots,
        ),
        tools = [ctx.attr._protoc[DefaultInfo].files_to_run, py3.files],
        outputs = [out_dir],
        mnemonic = "ProtocGenPy",
        progress_message = "Generating devtools Python protos, .pyi stubs, and grpclib services",
    )
    return [DefaultInfo(files = depset([out_dir]))]

devtools_py_proto = rule(
    implementation = _devtools_py_proto_impl,
    attrs = EXEC_PYTHON_ATTR | PROTOC_COMMON_ATTRS | {
        "protos": attr.label_list(mandatory = True, allow_files = True),
        "import_root": attr.string(mandatory = True),
        "binpb": attr.label(mandatory = True, allow_single_file = True),
        "plugin_packages": attr.label_list(mandatory = True, allow_files = True),
        "plugin_roots": attr.label_list(mandatory = True, allow_files = True),
        "out_dir": attr.string(default = "build/generated/proto"),
        "_script": attr.label(
            default = Label("//bazel/rules:py_proto_codegen.py"),
            allow_single_file = True,
        ),
    },
)
