"""Whole-program R8 release optimization rule."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_java//java/common:proguard_spec_info.bzl", "ProguardSpecInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")

def collect_runtime_jars(deps):
    """Returns a depset of transitive runtime JARs from `deps` providing `JavaInfo`."""
    return depset(transitive = [d[JavaInfo].transitive_runtime_jars for d in deps if JavaInfo in d])

def _r8_resource_set(_os, _inputs):
    return {"cpu": 8.0, "memory": 4096.0}

def _r8_release_dex_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    program_jars = [ctx.file.deploy_jar] if ctx.file.deploy_jar else collect_runtime_jars(ctx.attr.deps).to_list()

    transitive_specs = []
    for d in ctx.attr.deps:
        if ProguardSpecInfo in d:
            transitive_specs.append(d[ProguardSpecInfo].specs)
    all_specs = depset(ctx.files.proguard_specs, transitive = transitive_specs).to_list()

    out_dex_zip = ctx.actions.declare_file(ctx.attr.name + "_r8.dex.zip")
    out_mapping = ctx.actions.declare_file(ctx.attr.name + "_mapping.txt")
    outputs = [out_dex_zip, out_mapping]
    extra_inputs = [android_sdk.android_jar] + all_specs

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--release")
    args.add("--dex")
    args.add("--min-api", str(ctx.attr.min_api))
    args.add("--thread-count", str(ctx.attr.thread_count))
    args.add("--lib", android_sdk.android_jar.path)
    args.add("--pg-map-output", out_mapping.path)
    cfg_lines = []
    if not ctx.attr.minify:
        args.add("--no-tree-shaking")
        args.add("--no-minification")
        cfg_lines.append("-ignorewarnings")
    if not ctx.attr.optimize:
        cfg_lines.append("-dontoptimize")
    if cfg_lines:
        extra_cfg = ctx.actions.declare_file(ctx.attr.name + "_flags.pro")
        ctx.actions.write(extra_cfg, "\n".join(cfg_lines) + "\n")
        extra_inputs.append(extra_cfg)
        args.add("--pg-conf", extra_cfg.path)
    for spec in all_specs:
        args.add("--pg-conf", spec.path)

    out_art_profile = None
    if ctx.file.startup_profile:
        args.add("--startup-profile", ctx.file.startup_profile.path)
        extra_inputs.append(ctx.file.startup_profile)
    if ctx.file.baseline_profile:
        out_art_profile = ctx.actions.declare_file(ctx.attr.name + "_rewritten_baseline_prof.txt")
        outputs.append(out_art_profile)
        args.add("--art-profile", ctx.file.baseline_profile.path)
        args.add(out_art_profile.path)
        extra_inputs.append(ctx.file.baseline_profile)

    args.add("--output", out_dex_zip.path)
    args.add_all(program_jars)

    ctx.actions.run(
        mnemonic = "R8Optimize",
        progress_message = "Running R8 release optimization (%d threads) for %%{label}" % ctx.attr.thread_count,
        executable = ctx.executable._r8_runner,
        arguments = [args],
        inputs = depset(extra_inputs + program_jars),
        outputs = outputs,
        resource_set = _r8_resource_set,
    )

    groups = {
        "dex_zip": depset([out_dex_zip]),
        "mapping": depset([out_mapping]),
    }
    if out_art_profile:
        groups["rewritten_baseline_profile"] = depset([out_art_profile])
    return [
        DefaultInfo(files = depset([out_dex_zip])),
        OutputGroupInfo(**groups),
    ]

r8_release_dex = rule(
    implementation = _r8_release_dex_impl,
    attrs = {
        "deploy_jar": attr.label(allow_single_file = [".jar"]),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "proguard_specs": attr.label_list(allow_files = [".pro", ".cfg"]),
        "startup_profile": attr.label(allow_single_file = [".txt"]),
        "baseline_profile": attr.label(allow_single_file = [".txt"]),
        "minify": attr.bool(default = False),
        "optimize": attr.bool(default = True),
        "min_api": attr.int(default = ANDROID_MIN_SDK),
        "thread_count": attr.int(default = 8),
        "_r8_runner": attr.label(
            default = Label("//tools/apk-packer:r8_runner"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)
