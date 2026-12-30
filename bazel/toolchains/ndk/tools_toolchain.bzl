"""Execution-platform-aware NDK tool provider and proxy rule."""

NdkToolsInfo = provider(
    doc = "Resolved Android NDK LLVM binaries, runtime libraries, and sysroot files for an execution platform.",
    fields = [
        "clang",
        "clangxx",
        "lld",
        "lld_link",
        "llvm_ar",
        "llvm_dlltool",
        "llvm_nm",
        "llvm_objcopy",
        "llvm_objdump",
        "llvm_rc",
        "llvm_readelf",
        "llvm_readobj",
        "llvm_strip",
        "clang_format",
        "clang_builtin_headers",
        "libclang_files",
        "llvm_runtime_libs",
        "libclang_runtime_files",
        "android_min_sdk_stubs",
        "android_min_sdk_libc_stub",
        "android_arm64_libcxx_shared",
        "llvm_tool_files",
        "sysroot_files",
        "all_llvm_files",
    ],
)

def _ndk_tools_toolchain_impl(ctx):
    info = NdkToolsInfo(
        clang = ctx.file.clang,
        clangxx = ctx.file.clangxx,
        lld = ctx.file.lld,
        lld_link = ctx.file.lld_link,
        llvm_ar = ctx.file.llvm_ar,
        llvm_dlltool = ctx.file.llvm_dlltool,
        llvm_nm = ctx.file.llvm_nm,
        llvm_objcopy = ctx.file.llvm_objcopy,
        llvm_objdump = ctx.file.llvm_objdump,
        llvm_rc = ctx.file.llvm_rc,
        llvm_readelf = ctx.file.llvm_readelf,
        llvm_readobj = ctx.file.llvm_readobj,
        llvm_strip = ctx.file.llvm_strip,
        clang_format = ctx.file.clang_format,
        clang_builtin_headers = ctx.attr.clang_builtin_headers.files,
        libclang_files = ctx.file.libclang_files,
        llvm_runtime_libs = ctx.attr.llvm_runtime_libs.files,
        libclang_runtime_files = ctx.attr.libclang_runtime_files.files,
        android_min_sdk_stubs = ctx.attr.android_min_sdk_stubs.files,
        android_min_sdk_libc_stub = ctx.file.android_min_sdk_libc_stub,
        android_arm64_libcxx_shared = ctx.file.android_arm64_libcxx_shared,
        llvm_tool_files = ctx.attr.llvm_tool_files.files,
        sysroot_files = ctx.attr.sysroot_files.files,
        all_llvm_files = ctx.attr.all_llvm_files.files,
    )
    return [platform_common.ToolchainInfo(ndk = info)]

ndk_tools_toolchain = rule(
    implementation = _ndk_tools_toolchain_impl,
    attrs = {
        "clang": attr.label(mandatory = True, allow_single_file = True),
        "clangxx": attr.label(mandatory = True, allow_single_file = True),
        "lld": attr.label(mandatory = True, allow_single_file = True),
        "lld_link": attr.label(mandatory = True, allow_single_file = True),
        "llvm_ar": attr.label(mandatory = True, allow_single_file = True),
        "llvm_dlltool": attr.label(mandatory = True, allow_single_file = True),
        "llvm_nm": attr.label(mandatory = True, allow_single_file = True),
        "llvm_objcopy": attr.label(mandatory = True, allow_single_file = True),
        "llvm_objdump": attr.label(mandatory = True, allow_single_file = True),
        "llvm_rc": attr.label(mandatory = True, allow_single_file = True),
        "llvm_readelf": attr.label(mandatory = True, allow_single_file = True),
        "llvm_readobj": attr.label(mandatory = True, allow_single_file = True),
        "llvm_strip": attr.label(mandatory = True, allow_single_file = True),
        "clang_format": attr.label(mandatory = True, allow_single_file = True),
        "clang_builtin_headers": attr.label(mandatory = True),
        "libclang_files": attr.label(mandatory = True, allow_single_file = True),
        "llvm_runtime_libs": attr.label(mandatory = True),
        "libclang_runtime_files": attr.label(mandatory = True),
        "android_min_sdk_stubs": attr.label(mandatory = True),
        "android_min_sdk_libc_stub": attr.label(mandatory = True, allow_single_file = True),
        "android_arm64_libcxx_shared": attr.label(mandatory = True, allow_single_file = True),
        "llvm_tool_files": attr.label(mandatory = True),
        "sysroot_files": attr.label(mandatory = True),
        "all_llvm_files": attr.label(mandatory = True),
    },
)

def _ndk_tool_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    val = getattr(ndk, ctx.attr.tool)
    files = depset([val]) if type(val) == "File" else val
    return [DefaultInfo(
        files = files,
        runfiles = ctx.runfiles(transitive_files = files),
    )]

ndk_tool = rule(
    implementation = _ndk_tool_impl,
    attrs = {
        "tool": attr.string(mandatory = True),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)

def _ndk_strip_lib_impl(ctx):
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    src = getattr(ndk, ctx.attr.tool)
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ndk.llvm_strip,
        arguments = ["--strip-unneeded", "-o", out.path, src.path],
        inputs = depset(
            direct = [src, ndk.llvm_strip],
            transitive = [ndk.llvm_runtime_libs],
        ),
        outputs = [out],
        mnemonic = "NdkStripLib",
        progress_message = "Stripping NDK runtime library %s" % out.basename,
    )
    return [DefaultInfo(files = depset([out]))]

ndk_strip_lib = rule(
    implementation = _ndk_strip_lib_impl,
    attrs = {
        "tool": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
    },
    toolchains = ["//bazel/toolchains/ndk:tools_toolchain_type"],
)
