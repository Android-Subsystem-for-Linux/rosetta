"""Build rules for host/devtools (gVisor descriptor extraction, TS proto gen, revision, qjsc)."""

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

def _devtools_ts_proto_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.attr.out_dir)
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    buf_bin = ctx.toolchains["//bazel/toolchains/buf:toolchain_type"].binary
    proto_dir = ctx.file.buf_yaml.dirname

    ctx.actions.run(
        executable = py_exe,
        arguments = [
            ctx.file._script.path,
            buf_bin.path,
            ctx.executable.plugin_tool.path,
            proto_dir,
            ctx.file.binpb.path,
            out_dir.path,
        ],
        inputs = depset(
            direct = ctx.files.protos + [
                ctx.file._script,
                ctx.file.buf_yaml,
                ctx.file.binpb,
            ],
        ),
        tools = [ctx.attr.plugin_tool[DefaultInfo].files_to_run, buf_bin],
        env = {"BAZEL_BINDIR": ctx.bin_dir.path},
        outputs = [out_dir],
        mnemonic = "BufGenTs",
        progress_message = "Generating devtools TypeScript protos via buf",
    )
    return [DefaultInfo(files = depset([out_dir]))]

devtools_ts_proto = rule(
    implementation = _devtools_ts_proto_impl,
    attrs = {
        "protos": attr.label_list(mandatory = True, allow_files = True),
        "buf_yaml": attr.label(mandatory = True, allow_single_file = True),
        "binpb": attr.label(mandatory = True, allow_single_file = True),
        "plugin_tool": attr.label(
            mandatory = True,
            executable = True,
            cfg = "exec",
        ),
        "out_dir": attr.string(default = "build/generated/proto"),
        "_script": attr.label(
            default = Label("//host/devtools:scripts/run_buf_ts.py"),
            allow_single_file = True,
        ),
    },
    toolchains = [
        "@rules_python//python:toolchain_type",
        "//bazel/toolchains/buf:toolchain_type",
    ],
)

def _to_host_platform_impl(settings, _attr):
    # JS bundles are target-architecture-independent; build them under host_platform so
    # esbuild resolves its native binary for the machine running Node, while preserving
    # --stamp and sharing one bundle across cosmo_x64 and cosmo_arm64.
    return {
        "//command_line_option:platforms": [settings["//command_line_option:host_platform"]],
    }

_to_host_platform = transition(
    implementation = _to_host_platform_impl,
    inputs = ["//command_line_option:host_platform"],
    outputs = ["//command_line_option:platforms"],
)

def _qjsc_bytecode_impl(ctx):
    if len(ctx.files.src) != 1:
        fail("qjsc_bytecode src must produce exactly 1 JS bundle file")
    src = ctx.files.src[0]
    out = ctx.actions.declare_file(ctx.attr.out)
    args = ctx.actions.args()
    args.add("-m")
    args.add("-s")
    for mod in ctx.attr.modules:
        args.add("-M", mod)
    args.add("-N", ctx.attr.cname)
    args.add("-o", out)
    args.add(src)
    ctx.actions.run(
        executable = ctx.executable._qjsc,
        arguments = [args],
        inputs = [src],
        outputs = [out],
        mnemonic = "QjscBytecode",
        progress_message = "Compiling QuickJS bytecode %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out]))]

qjsc_bytecode = rule(
    implementation = _qjsc_bytecode_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            allow_single_file = True,
            cfg = _to_host_platform,
        ),
        "out": attr.string(mandatory = True),
        "cname": attr.string(mandatory = True),
        "modules": attr.string_list(default = ["devtools:sys", "devtools:h2", "devtools:npipe"]),
        "_qjsc": attr.label(
            default = Label("@quickjs_ng//:qjsc"),
            executable = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
