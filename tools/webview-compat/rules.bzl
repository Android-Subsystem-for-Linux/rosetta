"""Bazel rule applying Chromium 74+ WebView compatibility lowering to a static SvelteKit dist."""

load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_PNPM = Label("//bazel/toolchains/pnpm:toolchain_type")

def _webview_compat_dist_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")

    tool_srcs = ctx.files._workspace_srcs + ctx.files._tool_srcs
    lines = ["{}\t{}".format(f.path, f.short_path) for f in tool_srcs]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    py3 = resolve_exec_py3(ctx)
    node_info = ctx.toolchains["@rules_nodejs//nodejs:toolchain_type"].nodeinfo
    pnpm = ctx.toolchains[_PNPM]

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(ctx.attr._script.label.package)
    args.add(pnpm.binary)
    args.add(node_info.target_tool_path)
    args.add(pnpm.store)
    args.add(manifest)
    args.add_all([ctx.file.src], expand_directories = False)
    args.add_all([out_dir], expand_directories = False)
    args.add(ctx.attr.theme_style_id)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = tool_srcs + [
                ctx.file.src,
                ctx.file._script,
                pnpm.binary,
                pnpm.store,
                manifest,
            ] + list(node_info.tool_files),
        ),
        tools = [py3.files],
        outputs = [out_dir],
        mnemonic = "WebViewCompatDist",
        progress_message = "Applying legacy WebView compatibility to %{label}",
    )
    return [DefaultInfo(files = depset([out_dir]))]

webview_compat_dist = rule(
    implementation = _webview_compat_dist_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        src = attr.label(
            mandatory = True,
            allow_single_file = True,
        ),
        theme_style_id = attr.string(
            default = "",
            doc = "Optional runtime <style id=...> element tracked for CSS variable color-mix companions.",
        ),
        _script = attr.label(
            default = Label(":postprocess.py"),
            allow_single_file = True,
        ),
        _tool_srcs = attr.label(
            default = Label(":srcs"),
        ),
        _workspace_srcs = attr.label_list(
            default = [
                Label("//:package.json"),
                Label("//:pnpm-workspace.yaml"),
                Label("//:pnpm-lock.yaml"),
            ],
            allow_files = True,
        ),
    ),
    toolchains = [
        "@rules_nodejs//nodejs:toolchain_type",
        _PNPM,
    ],
)
