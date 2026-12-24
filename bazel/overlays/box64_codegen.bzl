"""Starlark rule running Box64's rebuild_wrappers.py and gen_dynacache_hashes.py hermetically."""

load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")
load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _box64_codegen_impl(ctx):
    py3 = resolve_exec_py3(ctx)

    out_wrapper_c = ctx.actions.declare_file("gen/wrapper.c")
    out_wrapper32_c = ctx.actions.declare_file("gen/wrapper32.c")
    out_dynacache_h = ctx.actions.declare_file("gen/src/dynacache_hashes.h")
    out_git_head_h = ctx.actions.declare_file("gen/src/git_head.h")
    out_gen_dir = ctx.actions.declare_directory("gen/src/wrapped/generated")
    out_gen32_dir = ctx.actions.declare_directory("gen/src/wrapped32/generated")
    out_marker = ctx.actions.declare_file("gen/.box64_gen")
    out_marker32 = ctx.actions.declare_file("gen/.box64_gen32")

    wrapper_args = ctx.actions.args()
    wrapper_args.add(ctx.file._runner)
    wrapper_args.add("wrappers")
    wrapper_args.add(py3.executable)
    wrapper_args.add(ctx.file.rebuild_script)
    wrapper_args.add(out_wrapper_c)
    wrapper_args.add_all([out_gen_dir], expand_directories = False)
    wrapper_args.add(out_marker)
    wrapper_args.add_all(ctx.files.wrapper_headers)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [wrapper_args],
        inputs = depset(
            direct = [
                ctx.file._runner,
                ctx.file.rebuild_script,
            ] + ctx.files.wrapper_headers,
        ),
        tools = [py3.files],
        outputs = [
            out_wrapper_c,
            out_gen_dir,
            out_marker,
        ],
        mnemonic = "Box64WrappersCodegen",
        progress_message = "Generating Box64 wrapper tables",
    )

    wrapper32_args = ctx.actions.args()
    wrapper32_args.add(ctx.file._runner)
    wrapper32_args.add("wrappers32")
    wrapper32_args.add(py3.executable)
    wrapper32_args.add(ctx.file.rebuild32_script)
    wrapper32_args.add(ctx.file.converter32_h)
    wrapper32_args.add(out_wrapper32_c)
    wrapper32_args.add_all([out_gen32_dir], expand_directories = False)
    wrapper32_args.add(out_marker32)
    wrapper32_args.add_all(ctx.files.wrapper32_headers)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [wrapper32_args],
        inputs = depset(
            direct = [
                ctx.file._runner,
                ctx.file.rebuild32_script,
                ctx.file.converter32_h,
            ] + ctx.files.wrapper32_headers,
        ),
        tools = [py3.files],
        outputs = [
            out_wrapper32_c,
            out_gen32_dir,
            out_marker32,
        ],
        mnemonic = "Box64Wrappers32Codegen",
        progress_message = "Generating Box64 32-bit wrapper tables",
    )

    dynacache_args = ctx.actions.args()
    dynacache_args.add(ctx.file._runner)
    dynacache_args.add("dynacache")
    dynacache_args.add(py3.executable)
    dynacache_args.add(ctx.file.dynacache_script)
    dynacache_args.add(ctx.file.root_marker)
    dynacache_args.add(out_dynacache_h)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [dynacache_args],
        inputs = depset(
            direct = [
                ctx.file._runner,
                ctx.file.dynacache_script,
                ctx.file.root_marker,
            ] + ctx.files.dynarec_srcs,
        ),
        tools = [py3.files],
        outputs = [out_dynacache_h],
        mnemonic = "Box64DynacacheCodegen",
        progress_message = "Generating Box64 dynacache hashes",
    )

    ctx.actions.write(
        output = out_git_head_h,
        content = '#define GITREV "nogit"\n',
    )

    box64_root = ctx.file.root_marker.dirname
    comp_ctx = cc_common.create_compilation_context(
        headers = depset([out_dynacache_h, out_git_head_h, out_gen_dir, out_gen32_dir]),
        quote_includes = depset([
            box64_root + "/src/include",
            box64_root + "/src",
            box64_root + "/src/emu",
            out_git_head_h.dirname,
            out_gen_dir.dirname,
            out_gen_dir.path,
            out_gen32_dir.dirname,
            out_gen32_dir.path,
        ]),
        includes = depset([
            out_git_head_h.dirname,
            out_gen_dir.dirname,
            out_gen_dir.path,
            out_gen32_dir.dirname,
            out_gen32_dir.path,
        ]),
    )

    return [
        DefaultInfo(files = depset([
            out_wrapper_c,
            out_wrapper32_c,
            out_dynacache_h,
            out_git_head_h,
            out_gen_dir,
            out_gen32_dir,
            out_marker,
            out_marker32,
        ])),
        CcInfo(compilation_context = comp_ctx),
        OutputGroupInfo(
            wrapper_c = depset([out_wrapper_c]),
            wrapper32_c = depset([out_wrapper32_c]),
            marker = depset([out_marker]),
            headers = depset([
                out_dynacache_h,
                out_git_head_h,
                out_gen_dir,
                out_gen32_dir,
                out_marker,
                out_marker32,
            ]),
        ),
    ]

box64_codegen = rule(
    implementation = _box64_codegen_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        rebuild_script = attr.label(mandatory = True, allow_single_file = True),
        rebuild32_script = attr.label(mandatory = True, allow_single_file = True),
        converter32_h = attr.label(mandatory = True, allow_single_file = True),
        dynacache_script = attr.label(mandatory = True, allow_single_file = True),
        root_marker = attr.label(mandatory = True, allow_single_file = True),
        wrapper_headers = attr.label_list(mandatory = True, allow_files = True),
        wrapper32_headers = attr.label_list(mandatory = True, allow_files = True),
        dynarec_srcs = attr.label_list(mandatory = True, allow_files = True),
        _runner = attr.label(default = Label("//bazel/overlays:box64_codegen.py"), allow_single_file = True),
    ),
)

def _box64_tests_manifest_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    out = ctx.actions.declare_file(ctx.label.name + ".json")

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("--mode", ctx.attr.mode)
    args.add(ctx.file.cmake_lists)
    args.add(out)
    args.add_all(ctx.files.data)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = [ctx.file._script, ctx.file.cmake_lists] + ctx.files.data),
        tools = [py3.files],
        outputs = [out],
        mnemonic = "Box64TestsManifest",
        progress_message = "Generating Box64 official %s tests manifest" % ctx.attr.mode,
    )
    return [DefaultInfo(files = depset([out]))]

box64_tests_manifest = rule(
    implementation = _box64_tests_manifest_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        cmake_lists = attr.label(mandatory = True, allow_single_file = True),
        data = attr.label_list(allow_files = True),
        mode = attr.string(default = "64bit", values = ["64bit", "32bit"]),
        _script = attr.label(default = Label("//bazel/overlays:box64_tests_manifest.py"), allow_single_file = True),
    ),
)
