"""ELF dynamic import/export/ABI audit gates using NDK llvm-readelf and llvm-nm."""

def _android_elf_audit_impl(ctx):
    stamp = ctx.actions.declare_file(ctx.label.name + ".ok")
    spec = ctx.actions.declare_file(ctx.label.name + ".spec.json")
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    ctx.actions.write(
        output = spec,
        content = json.encode({
            "mode": "android_api",
            "api_level": ctx.attr.api_level,
            "elf": ctx.file.elf.path,
            "stubs_dir": ctx.file._stubs_marker.dirname,
            "extra_providers": {
                f.basename: f.path
                for f in ctx.files.extra_providers
            },
            "required_exports": list(ctx.attr.required_exports),
            "allow_weak_undefined": ctx.attr.allow_weak_undefined,
        }),
    )

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ctx.file._readelf)
    args.add(ctx.file._nm)
    args.add(spec)
    args.add(stamp)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._script,
                ctx.file._readelf,
                ctx.file._nm,
                ctx.file._stubs_marker,
                ctx.file.elf,
                spec,
            ] + ctx.files.extra_providers + ctx.files._stubs + ctx.files._llvm_runtime_libs,
        ),
        outputs = [stamp],
        mnemonic = "ElfAudit",
        progress_message = "Auditing Android API %d ELF symbols for %s" % (ctx.attr.api_level, ctx.file.elf.basename),
    )
    return [
        DefaultInfo(files = depset([ctx.file.elf])),
        OutputGroupInfo(_validation = depset([stamp])),
    ]

android_elf_audit = rule(
    implementation = _android_elf_audit_impl,
    attrs = {
        "elf": attr.label(mandatory = True, allow_single_file = True),
        "api_level": attr.int(default = 26),
        "extra_providers": attr.label_list(allow_files = True),
        "required_exports": attr.string_list(),
        "allow_weak_undefined": attr.bool(default = True),
        "_script": attr.label(default = Label("//bazel/rules:elf_audit.py"), allow_single_file = True),
        "_readelf": attr.label(default = Label("@rosetta_ndk_tools//:llvm_readelf"), allow_single_file = True),
        "_nm": attr.label(default = Label("@rosetta_ndk_tools//:llvm_nm"), allow_single_file = True),
        "_llvm_runtime_libs": attr.label(default = Label("@rosetta_ndk_tools//:llvm_runtime_libs")),
        "_stubs": attr.label(default = Label("@rosetta_ndk_tools//:android_api26_stubs")),
        "_stubs_marker": attr.label(default = Label("@rosetta_ndk_tools//:android_api26_libc_stub"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
