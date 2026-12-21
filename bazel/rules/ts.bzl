"""Generic TypeScript library, Protobuf codegen, esbuild bundling, and Node test rules."""

load(":protoc.bzl", "PROTOC_COMMON_ATTRS", "collect_wkt_proto_roots")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_PNPM_TOOLCHAIN = Label("//bazel/toolchains/pnpm:toolchain_type")
_NODE_TOOLCHAIN = Label("@rules_nodejs//nodejs:toolchain_type")

TsLibraryInfo = provider(
    doc = "Reusable TypeScript library staged into node_modules/<package_name>.",
    fields = {
        "package_name": "Package specifier (e.g. '@scope/pkg').",
        "entry": "Entry file relative to the package root (e.g. 'src/index.ts').",
        "pkg_prefix": "Bazel package prefix stripped from src short_paths.",
        "srcs": "List of source File objects.",
        "proto_dirs": "List of generated proto directory File objects.",
        "proto_prefix": "Relative directory inside the package for proto_dirs.",
        "transitive": "Depset of all transitive TsLibraryInfo providers (including self).",
    },
)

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

def _strip_pkg_prefix(f, fallback_pkg_prefix):
    rel = f.short_path
    file_pkg = f.owner.package + "/" if f.owner and f.owner.package else fallback_pkg_prefix
    if file_pkg and rel.startswith(file_pkg):
        return rel[len(file_pkg):]
    return rel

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
        rel = _strip_pkg_prefix(f, pkg_prefix)
        lines.append("{}\t{}".format(f.short_path if use_short_path else f.path, rel))
    for d in proto_dirs:
        lines.append("{}\t{}".format(d.short_path if use_short_path else d.path, proto_prefix))
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")
    return manifest

def _collect_ts_deps(dep_targets):
    dep_infos = depset(
        transitive = [d[TsLibraryInfo].transitive for d in dep_targets],
    ).to_list()
    dep_files = []
    for info in dep_infos:
        dep_files.extend(info.srcs)
        dep_files.extend(info.proto_dirs)
    return dep_infos, dep_files

def _write_dep_manifest(ctx, dep_infos, use_short_path = False):
    manifest = ctx.actions.declare_file(ctx.label.name + ".dep_manifest.tsv")
    lines = []
    for info in dep_infos:
        for f in info.srcs:
            rel = _strip_pkg_prefix(f, info.pkg_prefix)
            lines.append("{}\t{}\t{}\t{}".format(
                info.package_name,
                info.entry,
                f.short_path if use_short_path else f.path,
                rel,
            ))
        for d in info.proto_dirs:
            lines.append("{}\t{}\t{}\t{}".format(
                info.package_name,
                info.entry,
                d.short_path if use_short_path else d.path,
                info.proto_prefix,
            ))
    ctx.actions.write(output = manifest, content = "\n".join(lines) + ("\n" if lines else ""))
    return manifest

def _ts_library_impl(ctx):
    pkg_prefix = ctx.label.package + "/" if ctx.label.package else ""
    info = TsLibraryInfo(
        package_name = ctx.attr.package_name,
        entry = ctx.attr.entry,
        pkg_prefix = pkg_prefix,
        srcs = ctx.files.srcs,
        proto_dirs = ctx.files.proto_dirs,
        proto_prefix = ctx.attr.proto_prefix,
        transitive = depset(
            direct = [],
            transitive = [d[TsLibraryInfo].transitive for d in ctx.attr.deps],
        ),
    )
    info = TsLibraryInfo(
        package_name = info.package_name,
        entry = info.entry,
        pkg_prefix = info.pkg_prefix,
        srcs = info.srcs,
        proto_dirs = info.proto_dirs,
        proto_prefix = info.proto_prefix,
        transitive = depset(
            direct = [info],
            transitive = [d[TsLibraryInfo].transitive for d in ctx.attr.deps],
        ),
    )
    return [
        DefaultInfo(files = depset(ctx.files.srcs)),
        info,
    ]

ts_library = rule(
    implementation = _ts_library_impl,
    attrs = {
        "package_name": attr.string(mandatory = True),
        "srcs": attr.label_list(allow_files = True, mandatory = True),
        "entry": attr.string(default = "src/index.ts"),
        "proto_dirs": attr.label_list(allow_files = True),
        "proto_prefix": attr.string(default = "gen"),
        "deps": attr.label_list(providers = [TsLibraryInfo]),
    },
)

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
        ctx.files.srcs,
        ctx.files.proto_dirs,
        ctx.attr.proto_prefix,
    )
    dep_infos, dep_files = _collect_ts_deps(ctx.attr.deps)
    dep_manifest = _write_dep_manifest(ctx, dep_infos)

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
    args.add("--dep-manifest", dep_manifest)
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
            direct = ctx.files.srcs + ctx.files.proto_dirs + dep_files + ctx.files._ws_srcs + [
                ctx.file._tool,
                ws_manifest,
                src_manifest,
                dep_manifest,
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
        "deps": attr.label_list(providers = [TsLibraryInfo]),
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
        ctx.files.srcs,
        ctx.files.proto_dirs,
        ctx.attr.proto_prefix,
        use_short_path = True,
    )
    dep_infos, dep_files = _collect_ts_deps(ctx.attr.deps)
    dep_manifest = _write_dep_manifest(ctx, dep_infos, use_short_path = True)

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
        "--dep-manifest",
        '"%s"' % dep_manifest.short_path,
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
        ctx.files.proto_dirs +
        dep_files +
        ctx.files._ws_srcs +
        [ctx.file._tool, ws_manifest, src_manifest, dep_manifest, pnpm.binary, pnpm.store] +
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
        "deps": attr.label_list(providers = [TsLibraryInfo]),
        "proto_dirs": attr.label_list(allow_files = True),
        "proto_prefix": attr.string(default = "gen"),
        "tsconfig": attr.string(default = ""),
        "test_entries": attr.string_list(default = []),
    },
    toolchains = [_NODE_TOOLCHAIN, _PNPM_TOOLCHAIN],
)
