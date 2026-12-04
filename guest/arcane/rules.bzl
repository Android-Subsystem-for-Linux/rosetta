"""Starlark rules building Arcane frontend and linux/arm64 static Go backend offline."""

def _strip_repo_prefix(f):
    path = f.short_path
    if path.startswith("../"):
        rest = path[3:]
        slash = rest.find("/")
        return rest[slash + 1:] if slash >= 0 else rest
    return path

def _arcane_frontend_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")

    srcs = ctx.files.srcs
    lines = ["{}\t{}".format(f.path, _strip_repo_prefix(f)) for f in srcs]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    node_info = ctx.toolchains["@rules_nodejs//nodejs:toolchain_type"].nodeinfo
    pnpm_bin = ctx.toolchains["//bazel/toolchains/pnpm:toolchain_type"].binary
    store_tar = ctx.toolchains["//guest/arcane:pnpm_store_toolchain_type"].binary

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(pnpm_bin)
    args.add(node_info.target_tool_path)
    args.add(store_tar)
    args.add(manifest)
    args.add_all([out_dir], expand_directories = False)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = srcs + [ctx.file._script, pnpm_bin, store_tar, manifest] + list(node_info.tool_files),
        ),
        outputs = [out_dir],
        mnemonic = "ArcaneFrontend",
        progress_message = "Building Arcane SvelteKit frontend offline",
    )
    return [DefaultInfo(files = depset([out_dir]))]

arcane_frontend = rule(
    implementation = _arcane_frontend_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "_script": attr.label(
            default = Label("//guest/arcane:build_frontend.py"),
            allow_single_file = True,
        ),
    },
    toolchains = [
        "@rules_python//python:toolchain_type",
        "@rules_nodejs//nodejs:toolchain_type",
        "//bazel/toolchains/pnpm:toolchain_type",
        "//guest/arcane:pnpm_store_toolchain_type",
    ],
)

def _arcane_backend_impl(ctx):
    out_bin = ctx.actions.declare_file(ctx.attr.out)
    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest.tsv")

    srcs = ctx.files.srcs
    lines = ["{}\t{}".format(f.path, _strip_repo_prefix(f)) for f in srcs]
    ctx.actions.write(output = manifest, content = "\n".join(lines) + "\n")

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    go_tc = ctx.toolchains["@io_bazel_rules_go//go:toolchain"]
    go_sdk = go_tc.sdk

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(go_sdk.go)
    args.add(ctx.file.modcache_tar)
    args.add(manifest)
    args.add_all([ctx.file.frontend_dist], expand_directories = False)
    args.add(ctx.file.frontend_pkg_json)
    args.add(ctx.info_file)
    args.add(out_bin)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(
            direct = srcs + [
                ctx.file._script,
                ctx.file.modcache_tar,
                manifest,
                ctx.file.frontend_dist,
                ctx.file.frontend_pkg_json,
                ctx.info_file,
                go_sdk.go,
            ],
            transitive = [
                go_sdk.srcs,
                go_sdk.libs,
                go_sdk.headers,
                go_sdk.tools,
            ],
        ),
        outputs = [out_bin],
        mnemonic = "ArcaneBackend",
        progress_message = "Building Arcane linux/arm64 Go backend offline",
    )
    return [DefaultInfo(files = depset([out_bin]), executable = out_bin)]

arcane_backend = rule(
    implementation = _arcane_backend_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "modcache_tar": attr.label(mandatory = True, allow_single_file = True),
        "frontend_dist": attr.label(mandatory = True, allow_single_file = True),
        "frontend_pkg_json": attr.label(mandatory = True, allow_single_file = True),
        "out": attr.string(default = "arcane"),
        "_script": attr.label(
            default = Label("//guest/arcane:build_backend.py"),
            allow_single_file = True,
        ),
    },
    executable = True,
    toolchains = [
        "@rules_python//python:toolchain_type",
        "@io_bazel_rules_go//go:toolchain",
    ],
)

def _arcane_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:linux_arm64_musl",
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:stamp": False,
        "@rules_rust//rust/settings:extra_rustc_flags": [],
    }

_arcane_transition = transition(
    implementation = _arcane_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:stamp",
        "@rules_rust//rust/settings:extra_rustc_flags",
    ],
)

def _arcane_image_impl(ctx):
    target = ctx.attr.src[0]
    return [
        target[DefaultInfo],
        target[OutputGroupInfo],
    ]

arcane_image = rule(
    implementation = _arcane_image_impl,
    attrs = {
        "src": attr.label(
            mandatory = True,
            cfg = _arcane_transition,
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
