"""Starlark rule for guest/xta64 simple_wrappers codegen."""

load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _xta64_simple_wrappers_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out = ctx.actions.declare_file(ctx.label.name + ".rs")
    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ndk.clang)
    args.add(ctx.file._sysroot_marker)
    args.add(ctx.file.box64_src_marker)
    args.add(ctx.file.box64_gen_marker)
    args.add(ctx.file.wrapper_c)
    args.add(out)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._script,
                ndk.clang,
                ctx.file._sysroot_marker,
                ctx.file.box64_src_marker,
                ctx.file.box64_gen_marker,
                ctx.file.wrapper_c,
            ] + ctx.files._sysroot + ctx.files.box64_headers + ctx.files.box64_gen_headers,
            transitive = [
                ndk.llvm_runtime_libs,
                ndk.clang_builtin_headers,
            ],
        ),
        tools = [py3.files],
        outputs = [out],
        mnemonic = "Xta64SimpleWrappers",
        progress_message = "Extracting Box64 simple wrappers list",
    )
    return [DefaultInfo(files = depset([out]))]

xta64_simple_wrappers = rule(
    implementation = _xta64_simple_wrappers_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        wrapper_c = attr.label(mandatory = True, allow_single_file = True),
        box64_src_marker = attr.label(mandatory = True, allow_single_file = True),
        box64_gen_marker = attr.label(mandatory = True, allow_single_file = True),
        box64_headers = attr.label_list(mandatory = True, allow_files = True),
        box64_gen_headers = attr.label_list(mandatory = True, allow_files = True),
        _script = attr.label(default = Label("//guest/xta64/linux:gen_simple_wrappers.py"), allow_single_file = True),
        _sysroot = attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot")),
        _sysroot_marker = attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot_marker"), allow_single_file = True),
    ),
    toolchains = [
        "//bazel/toolchains/ndk:tools_toolchain_type",
    ],
)
