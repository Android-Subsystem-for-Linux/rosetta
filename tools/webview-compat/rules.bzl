"""Bazel rule applying Chromium 74+ WebView compatibility lowering to a static SvelteKit dist."""

def _webview_compat_dist_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add(ctx.file.src.path)
    args.add("--out", out_dir.path)
    if ctx.attr.theme_style_id:
        args.add("--theme-style-id=" + ctx.attr.theme_style_id)

    ctx.actions.run(
        executable = ctx.executable._cli,
        arguments = [args],
        inputs = [ctx.file.src],
        outputs = [out_dir],
        env = {
            "BAZEL_BINDIR": ".",
            "CI": "true",
            "NODE_OPTIONS": "--max-old-space-size=4096",
        },
        mnemonic = "WebViewCompatDist",
        progress_message = "Applying legacy WebView compatibility to %{label}",
    )
    return [DefaultInfo(files = depset([out_dir]))]

webview_compat_dist = rule(
    implementation = _webview_compat_dist_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            allow_single_file = True,
        ),
        "theme_style_id": attr.string(
            default = "",
            doc = "Optional runtime <style id=...> element tracked for CSS variable color-mix companions.",
        ),
        "_cli": attr.label(
            default = Label(":cli"),
            executable = True,
            cfg = "exec",
        ),
    },
)
