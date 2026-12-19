"""Build rules for devtools/cli (gVisor descriptor extraction, Python proto gen, revision, mypy)."""

load("//bazel/rules:protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")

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
            ctx.file._script.path,
            ctx.version_file.path,
            "DEVTOOLS_REVISION",
            "dev",
            out.path,
        ],
        inputs = [ctx.file._script, ctx.version_file],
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
        "_script": attr.label(
            default = Label("//bazel/rules:extract_status_key.py"),
            allow_single_file = True,
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)

def _devtools_py_proto_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.attr.out_dir)
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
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
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = [ctx.file._script, ctx.file.binpb] +
                     proto_files +
                     ctx.files._wkt_protos +
                     ctx.files.plugin_packages +
                     ctx.files.plugin_roots,
        ),
        tools = [ctx.attr._protoc[DefaultInfo].files_to_run],
        outputs = [out_dir],
        mnemonic = "ProtocGenPy",
        progress_message = "Generating devtools Python protos, .pyi stubs, and grpclib services",
    )
    return [DefaultInfo(files = depset([out_dir]))]

devtools_py_proto = rule(
    implementation = _devtools_py_proto_impl,
    attrs = dict(
        PROTOC_COMMON_ATTRS,
        protos = attr.label_list(mandatory = True, allow_files = True),
        import_root = attr.string(mandatory = True),
        binpb = attr.label(mandatory = True, allow_single_file = True),
        plugin_packages = attr.label_list(mandatory = True, allow_files = True),
        plugin_roots = attr.label_list(mandatory = True, allow_files = True),
        out_dir = attr.string(default = "build/generated/proto"),
        _script = attr.label(
            default = Label("//bazel/rules:py_proto_codegen.py"),
            allow_single_file = True,
        ),
    ),
    toolchains = ["@rules_python//python:toolchain_type"],
)
