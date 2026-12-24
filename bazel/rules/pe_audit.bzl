"""PE DLL export/import/LoadConfig audit gate using NDK llvm-readobj."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _pe_audit_impl(ctx):
    stamp = ctx.actions.declare_file(ctx.label.name + ".ok")
    spec = ctx.actions.declare_file(ctx.label.name + ".spec.json")
    py3 = resolve_exec_py3(ctx)
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk

    ctx.actions.write(
        output = spec,
        content = json.encode({
            "dll": ctx.file.dll.path,
            "def_file": ctx.file.def_file.path,
            "expected_machine": ctx.attr.expected_machine,
            "allowed_imports": list(ctx.attr.allowed_imports),
            "require_chpe_v2": ctx.attr.require_chpe_v2,
            "raw_exports": list(ctx.attr.raw_exports),
        }),
    )

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ndk.llvm_readobj)
    args.add(spec)
    args.add(stamp)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._script,
                ndk.llvm_readobj,
                ctx.file.dll,
                ctx.file.def_file,
                spec,
            ],
            transitive = [ndk.llvm_runtime_libs],
        ),
        tools = [py3.files],
        outputs = [stamp],
        mnemonic = "PeAudit",
        progress_message = "Auditing PE DLL %s" % ctx.file.dll.basename,
    )
    return [
        DefaultInfo(files = depset([ctx.file.dll])),
        OutputGroupInfo(_validation = depset([stamp])),
    ]

pe_audit = rule(
    implementation = _pe_audit_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        dll = attr.label(mandatory = True, allow_single_file = [".dll"]),
        def_file = attr.label(mandatory = True, allow_single_file = [".def"]),
        expected_machine = attr.string(mandatory = True, values = ["ARM64", "ARM64EC"]),
        allowed_imports = attr.string_list(mandatory = True),
        require_chpe_v2 = attr.bool(default = False),
        raw_exports = attr.string_list(),
        _script = attr.label(default = Label("//bazel/rules:pe_audit.py"), allow_single_file = True),
    ),
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)
