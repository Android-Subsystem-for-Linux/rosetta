"""Build the SvelteKit WebUI static bundle using rules_js and vite-plus."""

load("@aspect_rules_js//js:providers.bzl", "JsInfo")

def _frontend_dist_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")

    srcs = ctx.files.srcs
    lines = ["{}\t{}".format(f.path, f.short_path) for f in srcs]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    coreutils = ctx.toolchains["@bazel_lib//lib:coreutils_toolchain_type"].coreutils_info
    node_info = ctx.toolchains["@rules_nodejs//nodejs:toolchain_type"].nodeinfo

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

    args = ctx.actions.args()
    args.add(coreutils.bin)
    args.add(ctx.executable._vp)
    args.add(node_info.target_tool_path)
    args.add(manifest)
    args.add(out_dir.path)
    args.add(bindir)
    args.add(ctx.label.package)

    ctx.actions.run_shell(
        command = """
set -eu
ROOT="$PWD"
COREUTILS="$ROOT/$1"
VP="$2"
NODE_BIN="$3"
MANIFEST="$4"
OUT="$5"
BINDIR="$6"
PKG="$7"
WORK="$( "$COREUTILS" mktemp -d "$ROOT/webui-fe.XXXXXX" )"
cleanup() { "$COREUTILS" rm -rf "$WORK"; }
trap cleanup EXIT

"$COREUTILS" mkdir -p "$WORK/$PKG"
while IFS="$(printf '\\t')" read -r src rel; do
    [ -n "$src" ] || continue
    dst="$WORK/$rel"
    "$COREUTILS" mkdir -p "$( "$COREUTILS" dirname "$dst" )"
    "$COREUTILS" cp "$src" "$dst"
done < "$MANIFEST"

if [ -e "$ROOT/$BINDIR/node_modules" ]; then
    "$COREUTILS" ln -s "$ROOT/$BINDIR/node_modules" "$WORK/node_modules"
fi
"$COREUTILS" ln -s "$ROOT/$BINDIR/$PKG/node_modules" "$WORK/$PKG/node_modules"
"$COREUTILS" mkdir -p "$OUT"
export PATH="$( "$COREUTILS" dirname "$ROOT/$NODE_BIN" ):$PATH"
export HOME="$WORK/home"
"$COREUTILS" mkdir -p "$HOME"
export CI=true
export NODE_OPTIONS="--max-old-space-size=4096"
export BAZEL_BINDIR="."
export BUILD_PATH="$ROOT/$OUT"
unset npm_config_prefix || true
cd "$WORK/$PKG"
"$ROOT/$VP" build
""",
        arguments = [args],
        inputs = depset(
            direct = srcs + [manifest] + list(node_info.tool_files),
            transitive = dep_inputs,
        ),
        tools = [
            coreutils.bin,
            ctx.attr._vp[DefaultInfo].files_to_run,
        ],
        outputs = [out_dir],
        mnemonic = "WebUiFrontend",
        progress_message = "Building WebUI SvelteKit frontend with rules_js",
    )
    return [DefaultInfo(files = depset([out_dir]))]

frontend_dist = rule(
    implementation = _frontend_dist_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "deps": attr.label_list(default = [], cfg = "exec"),
        "_vp": attr.label(
            default = Label(":vp"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = [
        "@bazel_lib//lib:coreutils_toolchain_type",
        "@rules_nodejs//nodejs:toolchain_type",
    ],
)
