"""Bazel rule applying Chromium 74+ WebView compatibility lowering to a static SvelteKit dist."""

def _webview_compat_dist_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    coreutils = ctx.toolchains["@bazel_lib//lib:coreutils_toolchain_type"].coreutils_info
    cli = ctx.executable._cli

    args = ctx.actions.args()
    args.add(coreutils.bin)
    args.add(cli)
    args.add(ctx.file.src.path)
    args.add(out_dir.path)
    args.add(ctx.attr.theme_style_id)

    ctx.actions.run_shell(
        command = """
set -eu
COREUTILS="$1"
CLI="$2"
SRC="$3"
OUT="$4"
THEME_STYLE_ID="$5"
"$COREUTILS" rm -rf "$OUT"
"$COREUTILS" cp -R "$SRC" "$OUT"
"$COREUTILS" chmod -R u+rwX,go+rX "$OUT"
if [ -n "$THEME_STYLE_ID" ]; then
    "$CLI" "$OUT" "--theme-style-id=$THEME_STYLE_ID"
else
    "$CLI" "$OUT"
fi
""",
        arguments = [args],
        inputs = [ctx.file.src],
        tools = [
            coreutils.bin,
            ctx.attr._cli[DefaultInfo].files_to_run,
        ],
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
    toolchains = [
        "@bazel_lib//lib:coreutils_toolchain_type",
    ],
)
