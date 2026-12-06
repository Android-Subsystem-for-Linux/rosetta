"""Distributed sharded D8 (RBE parallelizable) and whole-program R8 release optimization rules."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_java//java/common:proguard_spec_info.bzl", "ProguardSpecInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")

def _collect_runtime_jars(deps):
    jar_sets = []
    for d in deps:
        if JavaInfo in d:
            jar_sets.append(d[JavaInfo].transitive_runtime_jars)
    return depset(transitive = jar_sets).to_list()

def _sharded_d8_dex_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    all_jars = _collect_runtime_jars(ctx.attr.deps)
    num_shards = min(ctx.attr.shards, len(all_jars)) if all_jars else 1
    buckets = [[] for _ in range(num_shards)]
    for idx, jar in enumerate(all_jars):
        buckets[idx % num_shards].append(jar)

    shard_zips = []
    globals_zips = []
    for s_idx, bucket in enumerate(buckets):
        if not bucket:
            continue
        shard_zip = ctx.actions.declare_file("%s_shard_%d.dex.zip" % (ctx.attr.name, s_idx))
        globals_zip = ctx.actions.declare_file("%s_shard_%d.globals.zip" % (ctx.attr.name, s_idx))
        shard_zips.append(shard_zip)
        globals_zips.append(globals_zip)

        args = ctx.actions.args()
        args.use_param_file("@%s", use_always = True)
        args.set_param_file_format("multiline")
        args.add("--intermediate")
        args.add("--debug")
        args.add("--min-api", str(ctx.attr.min_api))
        args.add("--lib", android_sdk.android_jar.path)
        for cp in all_jars:
            args.add("--classpath", cp.path)
        args.add("--globals-output", globals_zip.path)
        args.add("--output", shard_zip.path)
        args.add_all(bucket)

        ctx.actions.run(
            mnemonic = "D8ShardCompile",
            progress_message = "D8 intermediate shard %d/%d for %%{label}" % (s_idx + 1, num_shards),
            executable = ctx.executable._d8_runner,
            arguments = [args],
            inputs = depset([android_sdk.android_jar] + all_jars),
            outputs = [shard_zip, globals_zip],
        )

    merged_zip = ctx.actions.declare_file(ctx.attr.name + "_merged.dex.zip")
    margs = ctx.actions.args()
    margs.use_param_file("@%s", use_always = True)
    margs.set_param_file_format("multiline")
    margs.add("--debug")
    margs.add("--min-api", str(ctx.attr.min_api))
    margs.add("--lib", android_sdk.android_jar.path)
    for g in globals_zips:
        margs.add("--globals", g.path)
    margs.add("--output", merged_zip.path)
    margs.add_all(shard_zips)

    ctx.actions.run(
        mnemonic = "D8ShardMerge",
        progress_message = "Merging %d D8 shards for %%{label}" % len(shard_zips),
        executable = ctx.executable._d8_runner,
        arguments = [margs],
        inputs = depset([android_sdk.android_jar] + shard_zips + globals_zips),
        outputs = [merged_zip],
    )
    return [DefaultInfo(files = depset([merged_zip]))]

sharded_d8_dex = rule(
    implementation = _sharded_d8_dex_impl,
    attrs = {
        "deploy_jar": attr.label(allow_single_file = [".jar"]),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "min_api": attr.int(default = ANDROID_MIN_SDK),
        "shards": attr.int(default = 8),
        "_d8_runner": attr.label(
            default = Label("//tools/apk-packer:d8_runner"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _r8_resource_set(_os, _inputs):
    return {"cpu": 8.0, "memory": 4096.0}

def _r8_release_dex_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    program_jars = [ctx.file.deploy_jar] if ctx.file.deploy_jar else _collect_runtime_jars(ctx.attr.deps)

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
    if not ctx.attr.minify:
        args.add("--no-tree-shaking")
        args.add("--no-minification")
        ignore_cfg = ctx.actions.declare_file(ctx.attr.name + "_no_minify.pro")
        ctx.actions.write(ignore_cfg, "-ignorewarnings\n")
        extra_inputs.append(ignore_cfg)
        args.add("--pg-conf", ignore_cfg.path)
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
