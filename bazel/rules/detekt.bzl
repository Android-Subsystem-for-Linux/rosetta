"""Type-resolved Detekt for handwritten Kotlin sources."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_kotlin//src/main/starlark/core/compile:common.bzl", "KtJvmInfo")
load("@rules_kotlin//src/main/starlark/core/plugin:providers.bzl", "KtCompilerPluginInfo")
load("//bazel/toolchains:android_versions.bzl", "KOTLIN_JVM_TARGET", "KOTLIN_LANGUAGE_VERSION")

def _paths(ctx, files):
    return ctx.configuration.host_path_separator.join([f.short_path for f in files])

KotlinAnalysisInputsInfo = provider(
    doc = "Handwritten Kotlin analysis inputs exported by detekt_test for whole-repo symbol indexing.",
    fields = [
        "srcs",
        "classpath",
        "plugins",
        "friends",
        "compiled_jars",
        "resource_jars",
    ],
)

_TargetMetadataInfo = provider(
    doc = "Kotlin compiler plugins, generated dep jars, and resource jars collected from a target's rule attributes.",
    fields = ["plugins", "generated_jars", "resource_jars"],
)

def _target_metadata_impl(_target, ctx):
    plugins = [p[KtCompilerPluginInfo] for p in getattr(ctx.rule.attr, "plugins", [])]
    gen_jars = []
    res_jars = []
    for dep in getattr(ctx.rule.attr, "deps", []):
        if JavaInfo not in dep or dep.label.workspace_name != "":
            continue
        if dep.label.name.endswith("_ksp_resources") or dep.label.name.endswith("_res"):
            res_jars.extend(dep[JavaInfo].runtime_output_jars)
        if dep.label.name.endswith("_hilt_bridge"):
            gen_jars.extend(dep[JavaInfo].runtime_output_jars)
        elif KtJvmInfo in dep and not [f for f in dep[KtJvmInfo].srcs if f.is_source]:
            gen_jars.extend(dep[JavaInfo].runtime_output_jars)
    return [_TargetMetadataInfo(
        plugins = plugins,
        generated_jars = depset(gen_jars),
        resource_jars = depset(res_jars),
    )]

_target_metadata = aspect(implementation = _target_metadata_impl)

def _detekt_test_impl(ctx):
    srcs = []
    plugins = []
    compiled_jars = []
    generated_jar_sets = []
    resource_jar_sets = []
    for target in ctx.attr.targets:
        srcs.extend([f for f in target[KtJvmInfo].srcs if f.is_source and f.extension == "kt"])
        plugins.extend(target[_TargetMetadataInfo].plugins)
        compiled_jars.extend(target[JavaInfo].runtime_output_jars)
        generated_jar_sets.append(target[_TargetMetadataInfo].generated_jars)
        resource_jar_sets.append(target[_TargetMetadataInfo].resource_jars)

    # Include generated bindings as bytecode and use the same internal visibility as kotlinc.
    cp = depset(ctx.files._stdlib, transitive = [
        dep[JavaInfo].transitive_compile_time_jars
        for dep in ctx.attr.targets
    ])
    runner = ctx.actions.declare_file(ctx.label.name + ".sh")
    command = [
        ctx.executable.cli.short_path,
        "--analysis-mode=full",
        "--fail-on-severity=Warning",
        "--language-version=" + KOTLIN_LANGUAGE_VERSION,
        "--api-version=" + KOTLIN_LANGUAGE_VERSION,
        "--jvm-target=" + KOTLIN_JVM_TARGET,
        "--config=" + ctx.file.config.short_path,
        "--classpath=" + _paths(ctx, cp.to_list()),
        "--input=" + _paths(ctx, srcs),
    ]
    plugin_jars = depset(transitive = [p.classpath for p in plugins])
    compiler_args = ["-Xplugin=" + jar.short_path for jar in plugin_jars.to_list()]
    for plugin in plugins:
        for option in plugin.options:
            compiler_args.extend(["-P", "plugin:%s:%s=%s" % (plugin.id, option.key, option.value)])
    friends = depset(
        compiled_jars,
        transitive = [t[KtJvmInfo].module_jars for t in ctx.attr.targets] + [
            t[JavaInfo].compile_jars
            for t in ctx.attr.targets
        ],
    )
    friends_list = friends.to_list()
    if friends_list:
        compiler_args.append("-Xfriend-paths=" + ",".join([f.short_path for f in friends_list]))
    if compiler_args:
        command.extend(["--"] + compiler_args)
    ctx.actions.write(runner, '#!/usr/bin/env bash\nexec "' + '" "'.join(command) + '"\n', is_executable = True)
    runfiles = ctx.runfiles(
        files = srcs + [ctx.file.config],
        transitive_files = depset(transitive = [cp, plugin_jars, friends]),
    )
    return [
        DefaultInfo(executable = runner, runfiles = runfiles.merge(ctx.attr.cli[DefaultInfo].default_runfiles)),
        KotlinAnalysisInputsInfo(
            srcs = srcs,
            classpath = cp,
            plugins = plugins,
            friends = friends,
            compiled_jars = depset(compiled_jars, transitive = generated_jar_sets),
            resource_jars = depset(transitive = resource_jar_sets),
        ),
    ]

_detekt_test = rule(
    implementation = _detekt_test_impl,
    test = True,
    attrs = {
        "targets": attr.label_list(mandatory = True, providers = [JavaInfo, KtJvmInfo], aspects = [_target_metadata]),
        "config": attr.label(default = Label("//bazel/lint:detekt.yml"), allow_single_file = True),
        "cli": attr.label(default = Label("//tools/lint-bridge:detekt_cli"), executable = True, cfg = "exec"),
        "_stdlib": attr.label(default = Label("@android_maven//:org_jetbrains_kotlin_kotlin_stdlib")),
    },
)

def detekt_test(name, visibility = None, **kwargs):
    _detekt_test(
        name = name,
        visibility = visibility or ["//bazel/lint:__pkg__"],
        **kwargs,
    )
