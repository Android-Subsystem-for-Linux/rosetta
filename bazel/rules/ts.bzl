"""Generic TypeScript Protobuf codegen, esbuild bundling, and Node test rules."""

load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_PNPM_TOOLCHAIN = Label("//bazel/toolchains/pnpm:toolchain_type")
_NODE_TOOLCHAIN = Label("@rules_nodejs//nodejs:toolchain_type")

_WORKSPACE_SRCS_ATTR = {
    "_ws_srcs": attr.label_list(
        default = [
            Label("//:package.json"),
            Label("//:pnpm-workspace.yaml"),
            Label("//:pnpm-lock.yaml"),
            Label("//tools/ts-proto:package.json"),
            Label("//tools/webview-compat:package.json"),
        ],
        allow_files = True,
    ),
    "_tool": attr.label(
        default = Label("//bazel/rules:ts_tool.py"),
        allow_single_file = True,
    ),
}

def _write_ws_manifest(ctx, use_short_path = False):
    manifest = ctx.actions.declare_file(ctx.label.name + ".ws_manifest.tsv")
    lines = [
        "{}\t{}".format(f.short_path if use_short_path else f.path, f.short_path)
        for f in ctx.files._ws_srcs
    ]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")
    return manifest

def _write_src_manifest(ctx, srcs, proto_dirs, proto_prefix, use_short_path = False):
    manifest = ctx.actions.declare_file(ctx.label.name + ".src_manifest.tsv")
    lines = []
    pkg_prefix = ctx.label.package + "/" if ctx.label.package else ""
    for f in srcs:
        rel = f.short_path
        file_pkg = f.owner.package + "/" if f.owner and f.owner.package else pkg_prefix
        if file_pkg and rel.startswith(file_pkg):
            rel = rel[len(file_pkg):]
        lines.append("{}\t{}".format(f.short_path if use_short_path else f.path, rel))
    for d in proto_dirs:
        lines.append("{}\t{}".format(d.short_path if use_short_path else d.path, proto_prefix))
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")
    return manifest

def _ts_proto_library_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    ws_manifest = _write_ws_manifest(ctx)
    proto_files = ctx.files.srcs
    import_root = ctx.attr.import_root or ctx.label.package
    wkt_roots = collect_wkt_proto_roots(ctx.files._wkt_protos)

    py3 = resolve_exec_py3(ctx)
    node_info = ctx.toolchains[_NODE_TOOLCHAIN].nodeinfo
    pnpm = ctx.toolchains[_PNPM_TOOLCHAIN]

    args = ctx.actions.args()
    args.add(ctx.file._tool)
    args.add("proto")
    args.add("--pnpm", pnpm.binary)
    args.add("--node", node_info.target_tool_path)
    args.add("--store", pnpm.store)
    args.add("--ws-manifest", ws_manifest)
    args.add("--protoc", ctx.executable._protoc)
    args.add_all([out_dir], before_each = "--out-dir", expand_directories = False)
    args.add("--include", import_root)
    args.add_all(wkt_roots, before_each = "--include")
    args.add_all(ctx.attr.ts_opts, before_each = "--ts-opt")
    args.add_all(proto_files)

    ctx.actions.run(
        mnemonic = "TsProtoGen",
        progress_message = "Generating TypeScript protos for %{label}",
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = proto_files + ctx.files._wkt_protos + ctx.files._ws_srcs + [
                ctx.file._tool,
                ws_manifest,
                pnpm.binary,
                pnpm.store,
            ] + list(node_info.tool_files),
        ),
        tools = [ctx.attr._protoc[DefaultInfo].files_to_run, py3.files],
        outputs = [out_dir],
    )
    return [DefaultInfo(files = depset([out_dir]))]

ts_proto_library = rule(
    implementation = _ts_proto_library_impl,
    attrs = EXEC_PYTHON_ATTR | PROTOC_COMMON_ATTRS | _WORKSPACE_SRCS_ATTR | {
        "srcs": attr.label_list(allow_files = [".proto"], mandatory = True),
        "import_root": attr.string(default = ""),
        "ts_opts": attr.string_list(
            default = [
                "client_generic",
                "eslint_disable",
                "long_type_number",
                "optimize_code_size",
                "ts_nocheck",
            ],
        ),
    },
    toolchains = [_NODE_TOOLCHAIN, _PNPM_TOOLCHAIN],
)

def _js_bundle_impl(ctx):
    out_file = ctx.outputs.out
    ws_manifest = _write_ws_manifest(ctx)
    src_manifest = _write_src_manifest(
        ctx,
        ctx.files.srcs + ctx.files.extra_srcs,
        ctx.files.proto_dirs,
        ctx.attr.proto_prefix,
    )

    py3 = resolve_exec_py3(ctx)
    node_info = ctx.toolchains[_NODE_TOOLCHAIN].nodeinfo
    pnpm = ctx.toolchains[_PNPM_TOOLCHAIN]

    args = ctx.actions.args()
    args.add(ctx.file._tool)
    args.add("bundle")
    args.add("--pnpm", pnpm.binary)
    args.add("--node", node_info.target_tool_path)
    args.add("--store", pnpm.store)
    args.add("--ws-manifest", ws_manifest)
    args.add("--src-manifest", src_manifest)
    args.add("--entry", ctx.attr.entry)
    args.add("--out", out_file)
    args.add("--format", ctx.attr.format)
    args.add("--target", ctx.attr.target)
    if ctx.attr.global_name:
        args.add("--global-name", ctx.attr.global_name)
    if ctx.attr.minify:
        args.add("--minify")

    ctx.actions.run(
        mnemonic = "JsBundle",
        progress_message = "Bundling JS artifact %{label}",
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = ctx.files.srcs + ctx.files.extra_srcs + ctx.files.proto_dirs + ctx.files._ws_srcs + [
                ctx.file._tool,
                ws_manifest,
                src_manifest,
                pnpm.binary,
                pnpm.store,
            ] + list(node_info.tool_files),
        ),
        tools = [py3.files],
        outputs = [out_file],
    )
    return [DefaultInfo(files = depset([out_file]))]

js_bundle = rule(
    implementation = _js_bundle_impl,
    attrs = EXEC_PYTHON_ATTR | _WORKSPACE_SRCS_ATTR | {
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "extra_srcs": attr.label_list(allow_files = True),
        "proto_dirs": attr.label_list(allow_files = True),
        "proto_prefix": attr.string(default = "gen"),
        "entry": attr.string(mandatory = True),
        "out": attr.output(mandatory = True),
        "format": attr.string(default = "iife"),
        "target": attr.string(default = "chrome74"),
        "global_name": attr.string(default = ""),
        "minify": attr.bool(default = True),
    },
    toolchains = [_NODE_TOOLCHAIN, _PNPM_TOOLCHAIN],
)

def _ts_test_impl(ctx):
    ws_manifest = _write_ws_manifest(ctx, use_short_path = True)
    src_manifest = _write_src_manifest(
        ctx,
        ctx.files.srcs + ctx.files.extra_srcs,
        ctx.files.proto_dirs,
        ctx.attr.proto_prefix,
        use_short_path = True,
    )

    py3 = resolve_exec_py3(ctx)
    node_info = ctx.toolchains[_NODE_TOOLCHAIN].nodeinfo
    pnpm = ctx.toolchains[_PNPM_TOOLCHAIN]

    runner = ctx.actions.declare_file(ctx.label.name + "_runner.sh")
    node_short = node_info.target_tool_path
    for f in node_info.tool_files:
        if f.path == node_info.target_tool_path:
            node_short = f.short_path
            break

    py_exec = py3.executable
    py_short = py_exec.short_path if type(py_exec) != "string" else py_exec

    cmd_parts = [
        'exec "$PY_BIN"',
        '"$RF_MAIN/%s"' % ctx.file._tool.short_path,
        "test",
        "--pnpm",
        '"%s"' % pnpm.binary.short_path,
        "--node",
        '"%s"' % node_short,
        "--store",
        '"%s"' % pnpm.store.short_path,
        "--ws-manifest",
        '"%s"' % ws_manifest.short_path,
        "--src-manifest",
        '"%s"' % src_manifest.short_path,
    ]
    if ctx.attr.tsconfig:
        cmd_parts.extend(["--tsconfig", '"%s"' % ctx.attr.tsconfig])
    for entry in ctx.attr.test_entries:
        cmd_parts.extend(["--test-entry", '"%s"' % entry])

    py_resolve = (
        'PY_BIN="$RF_ROOT/%s"' % py_short[3:] if py_short.startswith("../") else ('PY_BIN="%s"' % py_short if py_short.startswith("/") else 'PY_BIN="$RF_MAIN/%s"' % py_short)
    )
    script = "\n".join([
        "#!/bin/sh",
        "set -eu",
        'RF_ROOT="${TEST_SRCDIR:-${RUNFILES_DIR:-$PWD}}"',
        'RF_MAIN="$RF_ROOT/_main"',
        py_resolve,
        " ".join(cmd_parts),
        "",
    ])
    ctx.actions.write(output = runner, content = script, is_executable = True)

    runfile_list = (
        ctx.files.srcs +
        ctx.files.extra_srcs +
        ctx.files.proto_dirs +
        ctx.files._ws_srcs +
        [ctx.file._tool, ws_manifest, src_manifest, pnpm.binary, pnpm.store] +
        list(node_info.tool_files)
    )
    runfiles = ctx.runfiles(
        files = runfile_list,
        transitive_files = py3.files,
    )
    return [
        DefaultInfo(
            executable = runner,
            runfiles = runfiles,
        ),
    ]

ts_test = rule(
    implementation = _ts_test_impl,
    test = True,
    attrs = EXEC_PYTHON_ATTR | _WORKSPACE_SRCS_ATTR | {
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "extra_srcs": attr.label_list(allow_files = True),
        "proto_dirs": attr.label_list(allow_files = True),
        "proto_prefix": attr.string(default = "gen"),
        "tsconfig": attr.string(default = ""),
        "test_entries": attr.string_list(default = []),
    },
    toolchains = [_NODE_TOOLCHAIN, _PNPM_TOOLCHAIN],
)
