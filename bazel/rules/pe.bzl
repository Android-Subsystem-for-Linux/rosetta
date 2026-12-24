"""Starlark rules for cross-building freestanding Windows PE import libraries and DLLs using NDK LLVM."""

def _pe_import_lib_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".lib"))

    args = ctx.actions.args()
    args.add("-m", ctx.attr.machine)
    args.add("-d", ctx.file.def_file)
    args.add("-l", out)

    ctx.actions.run(
        executable = ndk.llvm_dlltool,
        arguments = [args],
        inputs = depset(
            direct = [
                ndk.llvm_dlltool,
                ndk.llvm_ar,
                ctx.file.def_file,
            ],
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeImportLib",
        progress_message = "Generating PE import library %s (%s)" % (out.basename, ctx.attr.machine),
    )
    return [DefaultInfo(files = depset([out]))]

pe_import_lib = rule(
    implementation = _pe_import_lib_impl,
    attrs = {
        "def_file": attr.label(mandatory = True, allow_single_file = [".def"]),
        "machine": attr.string(mandatory = True, values = ["arm64", "arm64ec"]),
        "out": attr.string(default = ""),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)

def _pe_dll_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".dll"))

    rust_libs = ctx.files.rust_libs
    import_libs = ctx.files.import_libs
    extra_objs = ctx.files.extra_objs

    args = ctx.actions.args()
    args.add("/MACHINE:" + ctx.attr.machine)
    args.add("/DLL")
    args.add("/NODEFAULTLIB")
    args.add("/NOENTRY")
    args.add("/Brepro")
    args.add("/DEF:" + ctx.file.def_file.path)
    args.add("/OUT:" + out.path)
    args.add_all(ctx.attr.linkflags)
    args.add_all(rust_libs)
    args.add_all(extra_objs)
    args.add_all(import_libs)

    ctx.actions.run(
        executable = ndk.lld_link,
        arguments = [args],
        inputs = depset(
            direct = [
                ndk.lld_link,
                ndk.lld,
                ctx.file.def_file,
            ] + rust_libs + extra_objs + import_libs,
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeDllLink",
        progress_message = "Linking PE DLL %s (%s)" % (out.basename, ctx.attr.machine),
    )
    return [DefaultInfo(files = depset([out]))]

pe_dll = rule(
    implementation = _pe_dll_impl,
    attrs = {
        "def_file": attr.label(mandatory = True, allow_single_file = [".def"]),
        "machine": attr.string(mandatory = True, values = ["ARM64", "ARM64EC"]),
        "rust_libs": attr.label_list(allow_files = [".lib", ".a"]),
        "import_libs": attr.label_list(allow_files = [".lib"]),
        "extra_objs": attr.label_list(allow_files = [".o", ".obj"]),
        "linkflags": attr.string_list(),
        "out": attr.string(default = ""),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)
