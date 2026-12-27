"""Reusable rules for building and typechecking SvelteKit workspaces with rules_js."""

load("@aspect_rules_js//js:providers.bzl", "JsInfo")

def _collect_js_inputs(ctx):
    dep_inputs = []
    bindir = ctx.bin_dir.path
    for dep in ctx.attr.deps:
        if JsInfo in dep:
            js = dep[JsInfo]
            dep_inputs.append(js.sources)
            dep_inputs.append(js.transitive_sources)
            dep_inputs.append(js.npm_sources)
        files = dep[DefaultInfo].files
        dep_inputs.append(files)
        if bindir == ctx.bin_dir.path:
            file_list = files.to_list()
            if file_list:
                bindir = file_list[0].root.path
    return dep_inputs, bindir

def _write_src_manifest(ctx):
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")
    lines = ["{}\t{}".format(f.path, f.short_path) for f in ctx.files.srcs]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")
    return manifest

def _stage_preamble(work_prefix, link_node_modules_entries):
    return """
set -eu
ROOT="$PWD"
COREUTILS="$ROOT/$1"
STAGE_SCRIPT="$ROOT/$2"
NODE_BIN="$3"
MANIFEST="$4"
BINDIR="$5"
PKG="$6"
shift 6
WORK="$( "$COREUTILS" mktemp -d "$ROOT/{prefix}.XXXXXX" )"
cleanup() {{ "$COREUTILS" rm -rf "$WORK"; }}
trap cleanup EXIT

"$ROOT/$NODE_BIN" "$STAGE_SCRIPT" "$MANIFEST" "$WORK" "$ROOT" "$BINDIR" "$PKG" "{link_entries}"
export PATH="$( "$COREUTILS" dirname "$ROOT/$NODE_BIN" ):$PATH"
export HOME="$WORK/home"
"$COREUTILS" mkdir -p "$HOME"
export CI=true
export NODE_OPTIONS="--max-old-space-size=4096"
export BAZEL_BINDIR="."
unset npm_config_prefix || true
cd "$WORK/$PKG"
""".format(
        prefix = work_prefix,
        link_entries = "1" if link_node_modules_entries else "0",
    )

def _run_sveltekit_action(
        ctx,
        *,
        work_prefix,
        link_node_modules_entries,
        extra_args,
        body,
        extra_tools,
        outputs,
        mnemonic,
        progress_message):
    manifest = _write_src_manifest(ctx)
    coreutils = ctx.toolchains["@bazel_lib//lib:coreutils_toolchain_type"].coreutils_info
    node_info = ctx.toolchains["@rules_nodejs//nodejs:toolchain_type"].nodeinfo
    dep_inputs, bindir = _collect_js_inputs(ctx)

    args = ctx.actions.args()
    args.add(coreutils.bin)
    args.add(ctx.file._stage_script)
    args.add(node_info.target_tool_path)
    args.add(manifest)
    args.add(bindir)
    args.add(ctx.label.package)
    for item in extra_args:
        args.add(item)

    ctx.actions.run_shell(
        command = _stage_preamble(work_prefix, link_node_modules_entries) + body,
        arguments = [args],
        inputs = depset(
            direct = ctx.files.srcs + [manifest, ctx.file._stage_script] + list(node_info.tool_files),
            transitive = dep_inputs,
        ),
        tools = [coreutils.bin] + extra_tools,
        outputs = outputs,
        mnemonic = mnemonic,
        progress_message = progress_message,
    )

def _sveltekit_dist_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    _run_sveltekit_action(
        ctx,
        work_prefix = "sveltekit-fe",
        link_node_modules_entries = False,
        extra_args = [ctx.executable.bundler, out_dir.path],
        body = """
BUNDLER="$1"
OUT="$2"
"$COREUTILS" mkdir -p "$ROOT/$OUT"
export BUILD_PATH="$ROOT/$OUT"
"$ROOT/$BUNDLER" build
""",
        extra_tools = [ctx.attr.bundler[DefaultInfo].files_to_run],
        outputs = [out_dir],
        mnemonic = "SvelteKitBuild",
        progress_message = "Building SvelteKit frontend %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out_dir]))]

def _sveltekit_check_impl(ctx):
    stamp = ctx.actions.declare_file(ctx.label.name + ".stamp")
    extra_args = [ctx.executable.svelte_kit, ctx.executable.svelte_check, stamp.path]
    extra_tools = [
        ctx.attr.svelte_kit[DefaultInfo].files_to_run,
        ctx.attr.svelte_check[DefaultInfo].files_to_run,
    ]
    paraglide_step = ""
    if ctx.attr.paraglide != None:
        extra_args.append(ctx.executable.paraglide)
        extra_tools.append(ctx.attr.paraglide[DefaultInfo].files_to_run)
        paraglide_step = '"$ROOT/$4" compile --project ./project.inlang --outdir ./src/lib/paraglide\n'
    _run_sveltekit_action(
        ctx,
        work_prefix = "sveltekit-check",
        link_node_modules_entries = True,
        extra_args = extra_args,
        body = paraglide_step + """
SVELTE_KIT="$1"
SVELTE_CHECK="$2"
STAMP="$3"
"$ROOT/$SVELTE_KIT" sync
"$ROOT/$SVELTE_CHECK" --tsgo --tsconfig ./tsconfig.json --threshold error
"$COREUTILS" touch "$ROOT/$STAMP"
""",
        extra_tools = extra_tools,
        outputs = [stamp],
        mnemonic = "SvelteKitCheck",
        progress_message = "Typechecking SvelteKit frontend %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([stamp]))]

def _sveltekit_check_test_impl(ctx):
    exe = ctx.actions.declare_file(ctx.label.name + ".sh")
    stamp = ctx.file.stamp
    ctx.actions.write(
        output = exe,
        content = '#!/bin/sh\nset -eu\ntest -f "$TEST_SRCDIR/$TEST_WORKSPACE/{}"\n'.format(stamp.short_path),
        is_executable = True,
    )
    return [DefaultInfo(executable = exe, runfiles = ctx.runfiles(files = [stamp]))]

_COMMON_ATTRS = {
    "srcs": attr.label_list(mandatory = True, allow_files = True),
    "deps": attr.label_list(default = [], cfg = "exec"),
    "_stage_script": attr.label(
        default = Label("//bazel/rules:stage_js_workspace.mjs"),
        allow_single_file = True,
    ),
}

_COMMON_TOOLCHAINS = [
    "@bazel_lib//lib:coreutils_toolchain_type",
    "@rules_nodejs//nodejs:toolchain_type",
]

sveltekit_dist = rule(
    implementation = _sveltekit_dist_impl,
    attrs = _COMMON_ATTRS | {
        "bundler": attr.label(mandatory = True, executable = True, cfg = "exec"),
    },
    toolchains = _COMMON_TOOLCHAINS,
)

sveltekit_check = rule(
    implementation = _sveltekit_check_impl,
    attrs = _COMMON_ATTRS | {
        "paraglide": attr.label(executable = True, cfg = "exec"),
        "svelte_kit": attr.label(mandatory = True, executable = True, cfg = "exec"),
        "svelte_check": attr.label(mandatory = True, executable = True, cfg = "exec"),
    },
    toolchains = _COMMON_TOOLCHAINS,
)

sveltekit_check_test = rule(
    implementation = _sveltekit_check_test_impl,
    test = True,
    attrs = {
        "stamp": attr.label(mandatory = True, allow_single_file = True),
    },
)
