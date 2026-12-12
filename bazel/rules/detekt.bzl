"""Type-resolved Detekt for handwritten Kotlin sources."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_kotlin//src/main/starlark/core/compile:common.bzl", "KtJvmInfo")
load("@rules_kotlin//src/main/starlark/core/plugin:providers.bzl", "KtCompilerPluginInfo")
load("//bazel/toolchains:android_versions.bzl", "KOTLIN_JVM_TARGET", "KOTLIN_LANGUAGE_VERSION")

def _paths(ctx, files):
    return ctx.configuration.host_path_separator.join([f.short_path for f in files])

_CompilerPlugins = provider(fields = ["plugins"])

def _plugins_impl(target, ctx):
    return [_CompilerPlugins(plugins = [p[KtCompilerPluginInfo] for p in ctx.rule.attr.plugins])]

_plugins = aspect(implementation = _plugins_impl)

def _detekt_test_impl(ctx):
    srcs = list(ctx.files.srcs)
    jars = list(ctx.files._stdlib) + ctx.files.classpath
    plugins = [p[KtCompilerPluginInfo] for p in ctx.attr.plugins]
    for target in ctx.attr.targets:
        srcs.extend([f for f in target[KtJvmInfo].srcs if f.is_source and f.extension == "kt"])
        plugins.extend(target[_CompilerPlugins].plugins)

    # Include generated bindings as bytecode and use the same internal visibility as kotlinc.
    cp = depset(jars, transitive = [
        dep[JavaInfo].transitive_compile_time_jars
        for dep in ctx.attr.targets + ctx.attr.deps
    ])
    runner = ctx.actions.declare_file(ctx.label.name + ".sh")
    command = [
        ctx.executable._cli.short_path,
        "--analysis-mode=full",
        "--fail-on-severity=Warning",
        "--language-version=" + KOTLIN_LANGUAGE_VERSION,
        "--api-version=" + KOTLIN_LANGUAGE_VERSION,
        "--jvm-target=" + KOTLIN_JVM_TARGET,
        "--config=" + ctx.file._config.short_path,
        "--classpath=" + _paths(ctx, cp.to_list()),
        "--input=" + _paths(ctx, srcs),
    ]
    plugin_jars = depset(transitive = [p.classpath for p in plugins])
    compiler_args = ["-Xplugin=" + jar.short_path for jar in plugin_jars.to_list()]
    for plugin in plugins:
        for option in plugin.options:
            compiler_args.extend(["-P", "plugin:%s:%s=%s" % (plugin.id, option.key, option.value)])
    friends = depset(transitive = [t[KtJvmInfo].module_jars for t in ctx.attr.targets])
    if friends:
        compiler_args.append("-Xfriend-paths=" + ",".join([f.short_path for f in friends.to_list()]))
    if compiler_args:
        command.extend(["--"] + compiler_args)
    ctx.actions.write(runner, '#!/usr/bin/env bash\nexec "' + '" "'.join(command) + '"\n', is_executable = True)
    runfiles = ctx.runfiles(files = srcs + [ctx.file._config], transitive_files = depset(transitive = [cp, plugin_jars]))
    return [DefaultInfo(executable = runner, runfiles = runfiles.merge(ctx.attr._cli[DefaultInfo].default_runfiles))]

detekt_test = rule(
    implementation = _detekt_test_impl,
    test = True,
    attrs = {
        "targets": attr.label_list(providers = [JavaInfo, KtJvmInfo], aspects = [_plugins]),
        "plugins": attr.label_list(providers = [KtCompilerPluginInfo], cfg = "exec"),
        "srcs": attr.label_list(allow_files = [".kt"]),
        "classpath": attr.label_list(allow_files = [".jar"]),
        "deps": attr.label_list(providers = [JavaInfo]),
        "_config": attr.label(default = Label("//bazel/lint:detekt.yml"), allow_single_file = True),
        "_stdlib": attr.label(default = Label("@android_maven//:org_jetbrains_kotlin_kotlin_stdlib")),
        "_cli": attr.label(default = Label("//tools/lint-bridge:detekt_cli"), executable = True, cfg = "exec"),
    },
)
