"""Whole-program R8 release optimization rule with optional multi-feature `--feature` splits."""

load("@rules_android//providers:providers.bzl", "AndroidLibraryResourceClassJarProvider")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_java//java/common:proguard_spec_info.bzl", "ProguardSpecInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")

def collect_runtime_jars(deps):
    """Returns a depset of transitive runtime JARs from `deps` providing `JavaInfo`."""
    return depset(transitive = [d[JavaInfo].transitive_runtime_jars for d in deps if JavaInfo in d])

def _collect_resource_class_jars(deps):
    return depset(
        transitive = [
            d[AndroidLibraryResourceClassJarProvider].jars
            for d in deps
            if AndroidLibraryResourceClassJarProvider in d
        ],
    )

def _r8_resource_set_1(_os, _inputs):
    return {"cpu": 1.0, "memory": 4096.0}

def _r8_resource_set_2(_os, _inputs):
    return {"cpu": 2.0, "memory": 4096.0}

def _r8_resource_set_4(_os, _inputs):
    return {"cpu": 4.0, "memory": 4096.0}

def _r8_resource_set_8(_os, _inputs):
    return {"cpu": 8.0, "memory": 4096.0}

def _r8_resource_set_16(_os, _inputs):
    return {"cpu": 16.0, "memory": 4096.0}

# Bazel requires resource_set callbacks to be top-level defs (no closures).
def _r8_resource_set_for(thread_count):
    if thread_count <= 1:
        return _r8_resource_set_1
    if thread_count <= 2:
        return _r8_resource_set_2
    if thread_count <= 4:
        return _r8_resource_set_4
    if thread_count <= 8:
        return _r8_resource_set_8
    return _r8_resource_set_16

def _r8_release_dex_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    base_runtime_jars = collect_runtime_jars(ctx.attr.deps).to_list()
    program_jars = [ctx.file.deploy_jar] if ctx.file.deploy_jar else base_runtime_jars

    transitive_specs = []
    for d in ctx.attr.deps:
        if ProguardSpecInfo in d:
            transitive_specs.append(d[ProguardSpecInfo].specs)
    for d in ctx.attr.feature_deps:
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

    groups = {
        "dex_zip": depset([out_dex_zip]),
        "mapping": depset([out_mapping]),
    }
    if out_art_profile:
        groups["rewritten_baseline_profile"] = depset([out_art_profile])

    if ctx.attr.feature_deps or ctx.attr.feature_r_jars:
        base_jar_paths = {f.path: True for f in base_runtime_jars}
        feature_deps_by_split = {}
        for dep, split_name in ctx.attr.feature_deps.items():
            feature_deps_by_split.setdefault(split_name, []).append(dep)
        feature_r_jars_by_split = {}
        for r_target, split_name in ctx.attr.feature_r_jars.items():
            for rf in r_target.files.to_list():
                feature_r_jars_by_split.setdefault(split_name, []).append(rf)
        all_splits = sorted(
            {s: True for s in list(feature_deps_by_split.keys()) + list(feature_r_jars_by_split.keys())}.keys(),
        )
        seen_feature_jars = {}
        for split_name in all_splits:
            split_deps = feature_deps_by_split.get(split_name, [])
            lib_r_paths = {
                f.path: True
                for f in _collect_resource_class_jars(split_deps).to_list()
            }
            split_jars = [
                f
                for f in collect_runtime_jars(split_deps).to_list()
                if f.path not in base_jar_paths and f.path not in lib_r_paths
            ]
            split_jars.extend(feature_r_jars_by_split.get(split_name, []))
            if not split_jars:
                fail("r8_release_dex %s feature '%s' has no feature JARs" % (ctx.label, split_name))
            out_feature_zip = ctx.actions.declare_file("%s_feature_%s.dex.zip" % (ctx.attr.name, split_name))
            outputs.append(out_feature_zip)
            groups["feature_" + split_name] = depset([out_feature_zip])
            for jar in split_jars:
                prev = seen_feature_jars.get(jar.path)
                if prev != None and prev != split_name:
                    fail(
                        "r8_release_dex %s feature JAR %s belongs to both '%s' and '%s'" % (
                            ctx.label,
                            jar.path,
                            prev,
                            split_name,
                        ),
                    )
                seen_feature_jars[jar.path] = split_name
                extra_inputs.append(jar)
                args.add("--feature", jar.path)
                args.add(out_feature_zip.path)

    args.add("--output", out_dex_zip.path)
    args.add_all(program_jars)

    ctx.actions.run(
        mnemonic = "R8Optimize",
        progress_message = "Running R8 release optimization (%d threads) for %%{label}" % ctx.attr.thread_count,
        executable = ctx.executable._r8_runner,
        arguments = [args],
        inputs = depset(extra_inputs + program_jars),
        outputs = outputs,
        resource_set = _r8_resource_set_for(ctx.attr.thread_count),
    )

    return [
        DefaultInfo(files = depset([out_dex_zip])),
        OutputGroupInfo(**groups),
    ]

r8_release_dex = rule(
    implementation = _r8_release_dex_impl,
    attrs = {
        "deploy_jar": attr.label(allow_single_file = [".jar"]),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "feature_deps": attr.label_keyed_string_dict(providers = [JavaInfo]),
        "feature_r_jars": attr.label_keyed_string_dict(allow_files = [".jar"]),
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
