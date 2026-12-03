"""Starlark rules for guest/xta64 simple_wrappers codegen and payload tree packing."""

def _xta64_simple_wrappers_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    out = ctx.actions.declare_file(ctx.label.name + ".rs")
    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ctx.file._clang)
    args.add(ctx.file._sysroot_marker)
    args.add(ctx.file.box64_src_marker)
    args.add(ctx.file.box64_gen_marker)
    args.add(ctx.file.wrapper_c)
    args.add(out)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._script,
                ctx.file._clang,
                ctx.file._sysroot_marker,
                ctx.file.box64_src_marker,
                ctx.file.box64_gen_marker,
                ctx.file.wrapper_c,
            ] + ctx.files._all_llvm + ctx.files._sysroot + ctx.files.box64_headers + ctx.files.box64_gen_headers,
        ),
        outputs = [out],
        mnemonic = "Xta64SimpleWrappers",
        progress_message = "Extracting Box64 simple wrappers list",
    )
    return [DefaultInfo(files = depset([out]))]

xta64_simple_wrappers = rule(
    implementation = _xta64_simple_wrappers_impl,
    attrs = {
        "wrapper_c": attr.label(mandatory = True, allow_single_file = True),
        "box64_src_marker": attr.label(mandatory = True, allow_single_file = True),
        "box64_gen_marker": attr.label(mandatory = True, allow_single_file = True),
        "box64_headers": attr.label_list(mandatory = True, allow_files = True),
        "box64_gen_headers": attr.label_list(mandatory = True, allow_files = True),
        "_script": attr.label(default = Label("//guest/xta64:gen_simple_wrappers.py"), allow_single_file = True),
        "_clang": attr.label(default = Label("@rosetta_ndk_tools//:clang"), allow_single_file = True),
        "_all_llvm": attr.label(default = Label("@rosetta_ndk_tools//:all_llvm_files")),
        "_sysroot": attr.label(default = Label("@winsys_guest_sysroot//:sysroot")),
        "_sysroot_marker": attr.label(default = Label("@winsys_guest_sysroot//:sysroot_marker"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)

def _xta64_payload_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ctx.file.boot)
    args.add(ctx.file.box64rc)
    args.add(ctx.file.license)
    args.add_all([out_dir], expand_directories = False)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset([ctx.file._script, ctx.file.boot, ctx.file.box64rc, ctx.file.license]),
        outputs = [out_dir],
        mnemonic = "PackXta64Payload",
        progress_message = "Packing xta64 guest payload",
    )
    return [DefaultInfo(files = depset([out_dir]))]

xta64_payload = rule(
    implementation = _xta64_payload_impl,
    attrs = {
        "boot": attr.label(mandatory = True, allow_single_file = True),
        "box64rc": attr.label(mandatory = True, allow_single_file = True),
        "license": attr.label(mandatory = True, allow_single_file = True),
        "_script": attr.label(default = Label("//guest/xta64:pack_payload.py"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
