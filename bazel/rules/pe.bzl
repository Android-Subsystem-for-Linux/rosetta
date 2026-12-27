"""Starlark rules for cross-building freestanding Windows PE import libraries, DLLs, and EXEs using NDK LLVM."""

def _pe_import_lib_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".lib"))

    args = ctx.actions.args()
    args.add("-m", ctx.attr.machine)
    if ctx.attr.kill_at:
        args.add("-k")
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
        "kill_at": attr.bool(default = False),
        "machine": attr.string(mandatory = True, values = ["arm64", "arm64ec", "i386", "i386:x86-64"]),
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

def _pe_c_exe_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".exe"))
    srcs = ctx.files.srcs
    if not srcs:
        fail("pe_c_exe {} requires at least one source file in srcs".format(ctx.label))
    hdrs = ctx.files.hdrs
    include_dirs = []
    seen_dirs = {}
    for hdr in hdrs:
        if hdr.dirname not in seen_dirs:
            seen_dirs[hdr.dirname] = True
            include_dirs.append(hdr.dirname)

    objs = []
    for src in srcs:
        obj_name = ctx.label.name + "_" + src.basename.removesuffix(".c") + ".obj"
        obj = ctx.actions.declare_file(obj_name)
        cc_args = ctx.actions.args()
        cc_args.add_all([
            "--target=" + ctx.attr.target_triple,
            "-ffreestanding",
            "-fno-stack-protector",
            "-fno-builtin",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
        ])
        for inc_dir in include_dirs:
            cc_args.add("-I" + inc_dir)
        cc_args.add("-c", src)
        cc_args.add("-o", obj)

        ctx.actions.run(
            executable = ndk.clang,
            arguments = [cc_args],
            inputs = depset(
                direct = [ndk.clang, src] + hdrs,
                transitive = [ndk.llvm_runtime_libs, ndk.clang_builtin_headers],
            ),
            outputs = [obj],
            mnemonic = "PeCCompile",
            progress_message = "Compiling PE C %s (%s)" % (src.basename, ctx.attr.target_triple),
        )
        objs.append(obj)

    import_libs = ctx.files.import_libs
    ld_args = ctx.actions.args()
    ld_args.add("/MACHINE:" + ctx.attr.machine)
    ld_args.add("/SUBSYSTEM:CONSOLE")
    ld_args.add("/NODEFAULTLIB")
    ld_args.add("/ENTRY:" + ctx.attr.entry)
    ld_args.add("/Brepro")
    ld_args.add("/OUT:" + out.path)
    ld_args.add_all(objs)
    ld_args.add_all(import_libs)

    ctx.actions.run(
        executable = ndk.lld_link,
        arguments = [ld_args],
        inputs = depset(
            direct = [ndk.lld_link, ndk.lld] + objs + import_libs,
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeExeLink",
        progress_message = "Linking PE EXE %s (%s)" % (out.basename, ctx.attr.machine),
    )
    return [DefaultInfo(files = depset([out]))]

pe_c_exe = rule(
    implementation = _pe_c_exe_impl,
    attrs = {
        "entry": attr.string(default = "mainCRTStartup"),
        "hdrs": attr.label_list(allow_files = [".h"]),
        "import_libs": attr.label_list(allow_files = [".lib"]),
        "machine": attr.string(mandatory = True, values = ["X64", "X86"]),
        "out": attr.string(default = ""),
        "srcs": attr.label_list(allow_files = [".c"], mandatory = True),
        "target_triple": attr.string(mandatory = True),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)
