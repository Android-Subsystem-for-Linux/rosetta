"""Starlark rule running Box64's rebuild_wrappers.py and gen_dynacache_hashes.py hermetically."""

load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")

def _box64_codegen_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    out_wrapper_c = ctx.actions.declare_file("gen/wrapper.c")
    out_dynacache_h = ctx.actions.declare_file("gen/src/dynacache_hashes.h")
    out_git_head_h = ctx.actions.declare_file("gen/src/git_head.h")
    out_gen_dir = ctx.actions.declare_directory("gen/src/wrapped/generated")
    out_marker = ctx.actions.declare_file("gen/.box64_gen")

    args = ctx.actions.args()
    args.add(ctx.file._runner)
    args.add(py_exe)
    args.add(ctx.file.rebuild_script)
    args.add(ctx.file.dynacache_script)
    args.add(ctx.file.root_marker)
    args.add(out_wrapper_c)
    args.add(out_dynacache_h)
    args.add(out_git_head_h)
    args.add_all([out_gen_dir], expand_directories = False)
    args.add(out_marker)
    args.add_all(ctx.files.wrapper_headers)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._runner,
                ctx.file.rebuild_script,
                ctx.file.dynacache_script,
                ctx.file.root_marker,
            ] + ctx.files.wrapper_headers + ctx.files.dynarec_srcs,
        ),
        outputs = [
            out_wrapper_c,
            out_dynacache_h,
            out_git_head_h,
            out_gen_dir,
            out_marker,
        ],
        mnemonic = "Box64Codegen",
        progress_message = "Generating Box64 wrapper tables and dynacache hashes",
    )

    box64_root = ctx.file.root_marker.dirname
    comp_ctx = cc_common.create_compilation_context(
        headers = depset([out_dynacache_h, out_git_head_h, out_gen_dir]),
        quote_includes = depset([
            box64_root + "/src/include",
            box64_root + "/src",
            box64_root + "/src/emu",
            out_git_head_h.dirname,
            out_gen_dir.dirname,
            out_gen_dir.path,
        ]),
        includes = depset([out_git_head_h.dirname, out_gen_dir.dirname, out_gen_dir.path]),
    )

    return [
        DefaultInfo(files = depset([out_wrapper_c, out_dynacache_h, out_git_head_h, out_gen_dir, out_marker])),
        CcInfo(compilation_context = comp_ctx),
        OutputGroupInfo(
            wrapper_c = depset([out_wrapper_c]),
            marker = depset([out_marker]),
            headers = depset([out_dynacache_h, out_git_head_h, out_gen_dir, out_marker]),
        ),
    ]

box64_codegen = rule(
    implementation = _box64_codegen_impl,
    attrs = {
        "rebuild_script": attr.label(mandatory = True, allow_single_file = True),
        "dynacache_script": attr.label(mandatory = True, allow_single_file = True),
        "root_marker": attr.label(mandatory = True, allow_single_file = True),
        "wrapper_headers": attr.label_list(mandatory = True, allow_files = True),
        "dynarec_srcs": attr.label_list(mandatory = True, allow_files = True),
        "_runner": attr.label(default = Label("//bazel/overlays:box64_codegen.py"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)

def _box64_tests_manifest_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    out = ctx.actions.declare_file("official_tests_manifest.json")

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ctx.file.cmake_lists)
    args.add(out)
    args.add_all(ctx.files.data)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(direct = [ctx.file._script, ctx.file.cmake_lists] + ctx.files.data),
        outputs = [out],
        mnemonic = "Box64TestsManifest",
        progress_message = "Generating Box64 official tests manifest",
    )
    return [DefaultInfo(files = depset([out]))]

box64_tests_manifest = rule(
    implementation = _box64_tests_manifest_impl,
    attrs = {
        "cmake_lists": attr.label(mandatory = True, allow_single_file = True),
        "data": attr.label_list(allow_files = True),
        "_script": attr.label(default = Label("//bazel/overlays:box64_tests_manifest.py"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
