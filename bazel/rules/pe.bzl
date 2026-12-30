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

def _find_clang_builtin_include_dir(ndk):
    candidates = [
        f
        for f in ndk.clang_builtin_headers.to_list()
        if f.basename == "stdarg.h"
    ]
    if not candidates:
        fail("NDK clang_builtin_headers is missing stdarg.h")
    best = candidates[0]
    for f in candidates[1:]:
        if len(f.path) < len(best.path):
            best = f
    return best.dirname

def _unique_dirnames(files):
    dirs = []
    seen = {}
    for f in files:
        if f.dirname not in seen:
            seen[f.dirname] = True
            dirs.append(f.dirname)
    return dirs

def _compile_pe_c_objs(ctx, ndk):
    builtin_inc = _find_clang_builtin_include_dir(ndk)
    sys_inc_dirs = _unique_dirnames(ctx.files.system_include_anchors)
    hdr_inputs = ctx.files.hdrs + ctx.files.system_include_anchors

    objs = []
    for idx, src in enumerate(ctx.files.srcs):
        obj_name = "{}_{}_{}.obj".format(ctx.label.name, idx, src.basename.removesuffix(".c"))
        obj = ctx.actions.declare_file(obj_name)
        cc_args = ctx.actions.args()
        cc_args.add_all([
            "--target=" + ctx.attr.target_triple,
            "-O2",
            "-nostdinc",
        ])
        cc_args.add_all(ctx.attr.copts)
        for inc_dir in sys_inc_dirs:
            cc_args.add("-isystem", inc_dir)
        cc_args.add("-isystem", builtin_inc)
        cc_args.add("-c", src)
        cc_args.add("-o", obj)

        ctx.actions.run(
            executable = ndk.clang,
            arguments = [cc_args],
            inputs = depset(
                direct = [ndk.clang, src] + hdr_inputs,
                transitive = [ndk.llvm_runtime_libs, ndk.clang_builtin_headers],
            ),
            outputs = [obj],
            mnemonic = "PeCCompile",
            progress_message = "Compiling PE C %s (%s)" % (src.basename, ctx.attr.target_triple),
        )
        objs.append(obj)
    return objs

def _pe_rc_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".res"))

    args = ctx.actions.args()
    args.add("/no-preprocess")
    for inc_dir in _unique_dirnames(ctx.files.data):
        args.add("/I", inc_dir)
    args.add("/FO", out)
    args.add("--", ctx.file.src)

    ctx.actions.run(
        executable = ndk.llvm_rc,
        arguments = [args],
        inputs = depset(
            direct = [ndk.llvm_rc, ctx.file.src] + ctx.files.data,
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeRcCompile",
        progress_message = "Compiling PE resource %s" % out.basename,
    )
    return [DefaultInfo(files = depset([out]))]

pe_rc = rule(
    implementation = _pe_rc_impl,
    attrs = {
        "data": attr.label_list(allow_files = True),
        "out": attr.string(default = ""),
        "src": attr.label(mandatory = True, allow_single_file = [".rc"]),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)

def _pe_c_dll_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".dll"))
    if not ctx.files.srcs:
        fail("pe_c_dll {} requires at least one source file in srcs".format(ctx.label))
    objs = _compile_pe_c_objs(ctx, ndk)
    libs = ctx.files.libs

    ld_args = ctx.actions.args()
    ld_args.add("/MACHINE:" + ctx.attr.machine)
    ld_args.add("/DLL")
    ld_args.add("/NODEFAULTLIB")
    if ctx.attr.entry:
        ld_args.add("/ENTRY:" + ctx.attr.entry)
    else:
        ld_args.add("/NOENTRY")
    ld_args.add("/Brepro")
    ld_args.add("/DEF:" + ctx.file.def_file.path)
    ld_args.add("/OUT:" + out.path)
    ld_args.add_all(objs)
    ld_args.add_all(libs)

    ctx.actions.run(
        executable = ndk.lld_link,
        arguments = [ld_args],
        inputs = depset(
            direct = [ndk.lld_link, ndk.lld, ctx.file.def_file] + objs + libs,
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeCDllLink",
        progress_message = "Linking PE DLL %s (%s)" % (out.basename, ctx.attr.machine),
    )
    return [DefaultInfo(files = depset([out]))]

pe_c_dll = rule(
    implementation = _pe_c_dll_impl,
    attrs = {
        "copts": attr.string_list(),
        "def_file": attr.label(mandatory = True, allow_single_file = [".def"]),
        "entry": attr.string(default = ""),
        "hdrs": attr.label_list(allow_files = True),
        "libs": attr.label_list(allow_files = [".a", ".lib"]),
        "machine": attr.string(mandatory = True, values = ["X64", "X86", "ARM64", "ARM64EC"]),
        "out": attr.string(default = ""),
        "srcs": attr.label_list(allow_files = [".c"], mandatory = True),
        "system_include_anchors": attr.label_list(allow_files = True),
        "target_triple": attr.string(mandatory = True),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)

def _pe_mingw_exe_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.attr.out or (ctx.label.name + ".exe"))
    if not ctx.files.srcs:
        fail("pe_mingw_exe {} requires at least one source file in srcs".format(ctx.label))
    objs = _compile_pe_c_objs(ctx, ndk)

    as_inc_dirs = _unique_dirnames(ctx.files.as_include_anchors)
    as_hdr_inputs = ctx.files.as_hdrs + ctx.files.as_include_anchors
    for idx, src in enumerate(ctx.files.as_srcs):
        obj_name = "{}_asm_{}_{}.obj".format(ctx.label.name, idx, src.basename)
        obj = ctx.actions.declare_file(obj_name)
        as_args = ctx.actions.args()
        as_args.add("--target=" + ctx.attr.target_triple)
        for inc_dir in as_inc_dirs:
            as_args.add("-I", inc_dir)
        as_args.add_all(ctx.attr.asopts)
        as_args.add("-c", src)
        as_args.add("-o", obj)
        ctx.actions.run(
            executable = ndk.clang,
            arguments = [as_args],
            inputs = depset(
                direct = [ndk.clang, src] + as_hdr_inputs,
                transitive = [ndk.llvm_runtime_libs],
            ),
            outputs = [obj],
            mnemonic = "PeAsmCompile",
            progress_message = "Assembling PE %s (%s)" % (src.basename, ctx.attr.target_triple),
        )
        objs.append(obj)

    crt_begin = ctx.files.crt_begin_objs
    crt_end = ctx.files.crt_end_objs
    res_files = ctx.files.res_files
    libs = ctx.files.libs

    ld_args = ctx.actions.args()
    ld_args.add("-lldmingw")
    ld_args.add("/MACHINE:" + ctx.attr.machine)
    ld_args.add("/SUBSYSTEM:CONSOLE")
    ld_args.add("/NODEFAULTLIB")
    ld_args.add("/ENTRY:" + ctx.attr.entry)
    ld_args.add("/Brepro")
    ld_args.add("/OUT:" + out.path)
    ld_args.add_all(crt_begin)
    ld_args.add_all(objs)
    ld_args.add_all(res_files)
    ld_args.add_all(libs)
    ld_args.add_all(crt_end)

    ctx.actions.run(
        executable = ndk.lld_link,
        arguments = [ld_args],
        inputs = depset(
            direct = [ndk.lld_link, ndk.lld] + crt_begin + objs + res_files + libs + crt_end,
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "PeMingwExeLink",
        progress_message = "Linking PE MinGW EXE %s (%s)" % (out.basename, ctx.attr.machine),
    )
    return [DefaultInfo(files = depset([out]))]

pe_mingw_exe = rule(
    implementation = _pe_mingw_exe_impl,
    attrs = {
        "as_hdrs": attr.label_list(allow_files = True),
        "as_include_anchors": attr.label_list(allow_files = True),
        "as_srcs": attr.label_list(allow_files = [".S", ".s"]),
        "asopts": attr.string_list(),
        "copts": attr.string_list(),
        "crt_begin_objs": attr.label_list(allow_files = [".o", ".obj"]),
        "crt_end_objs": attr.label_list(allow_files = [".o", ".obj"]),
        "entry": attr.string(default = "mainCRTStartup"),
        "hdrs": attr.label_list(allow_files = True),
        "libs": attr.label_list(allow_files = [".a", ".lib"]),
        "machine": attr.string(mandatory = True, values = ["X64", "X86"]),
        "out": attr.string(default = ""),
        "res_files": attr.label_list(allow_files = [".res"]),
        "srcs": attr.label_list(allow_files = [".c"], mandatory = True),
        "system_include_anchors": attr.label_list(allow_files = True),
        "target_triple": attr.string(mandatory = True),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)
