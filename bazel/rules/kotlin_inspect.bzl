"""Whole-repository cross-platform Kotlin Qodana inspection test rule."""

load("//bazel/toolchains:android_versions.bzl", "KOTLIN_JVM_TARGET", "KOTLIN_LANGUAGE_VERSION")
load(":kotlin_analysis.bzl", "KotlinAnalysisInputsInfo")

def _kotlin_inspect_test_impl(ctx):
    qodana_tc = ctx.toolchains["//bazel/toolchains/qodana:toolchain_type"].qodana
    modules = []
    direct_files = [ctx.file.config]
    if qodana_tc.home != None:
        direct_files.append(qodana_tc.home)
    qodana_home = qodana_tc.home.short_path if qodana_tc.home != None else qodana_tc.preinstalled_home
    transitive_sets = []

    for analysis_target in ctx.attr.analysis_targets:
        info = analysis_target[KotlinAnalysisInputsInfo]
        if not info.srcs:
            continue
        direct_files.extend(info.srcs)
        transitive_sets.append(info.classpath)
        transitive_sets.append(info.friends)
        transitive_sets.append(info.self_jars)

        plugin_jars = depset(transitive = [p.classpath for p in info.plugins])
        plugin_options = []
        for plugin in info.plugins:
            for option in plugin.options:
                plugin_options.append("plugin:%s:%s=%s" % (plugin.id, option.key, option.value))

        modules.append({
            "id": info.module_id,
            "isTest": info.is_test,
            "srcs": [f.short_path for f in info.srcs],
            "classpath": [f.short_path for f in info.classpath.to_list()],
            "friends": [f.short_path for f in info.friends.to_list()],
            "selfJars": [f.short_path for f in info.self_jars.to_list()],
            "plugins": [f.basename for f in plugin_jars.to_list()],
            "pluginOptions": plugin_options,
        })

    manifest = ctx.actions.declare_file(ctx.label.name + "_manifest.json")
    ctx.actions.write(
        manifest,
        json.encode_indent(
            {
                "qodanaHome": qodana_home,
                "qodanaYaml": ctx.file.config.short_path,
                "languageVersion": KOTLIN_LANGUAGE_VERSION,
                "jvmTarget": KOTLIN_JVM_TARGET,
                "modules": modules,
            },
            indent = "  ",
        ) + "\n",
    )

    runner = ctx.actions.declare_file(ctx.label.name + "_runner.sh")
    ctx.actions.write(
        runner,
        "\n".join([
            "#!/usr/bin/env bash",
            "set -euo pipefail",
            'export JAVA_RUNFILES="${JAVA_RUNFILES:-${RUNFILES_DIR:-${TEST_SRCDIR}}}"',
            'exec "%s" --manifest "%s"' % (
                ctx.executable._qodana_bridge.short_path,
                manifest.short_path,
            ),
            "",
        ]),
        is_executable = True,
    )

    runfiles = ctx.runfiles(
        files = direct_files + [manifest, ctx.executable._qodana_bridge],
        transitive_files = depset(transitive = transitive_sets),
    ).merge(ctx.attr._qodana_bridge[DefaultInfo].default_runfiles)

    return [
        DefaultInfo(
            executable = runner,
            files = depset([runner, manifest]),
            runfiles = runfiles,
        ),
    ]

_kotlin_inspect_test = rule(
    implementation = _kotlin_inspect_test_impl,
    test = True,
    attrs = {
        "analysis_targets": attr.label_list(mandatory = True, providers = [KotlinAnalysisInputsInfo]),
        "config": attr.label(default = Label("//bazel/lint:qodana.yaml"), allow_single_file = True),
        "_qodana_bridge": attr.label(
            default = Label("//tools/lint-bridge/qodana:qodana_bridge"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = [
        "//bazel/toolchains/qodana:toolchain_type",
    ],
)

def kotlin_inspect_test(name, analysis_targets, config = "//bazel/lint:qodana.yaml", size = "large", **kwargs):
    _kotlin_inspect_test(
        name = name,
        analysis_targets = analysis_targets,
        config = config,
        size = size,
        **kwargs,
    )

def kotlin_inspect_shards(prefix, shards, analysis_targets, config = "//bazel/lint:qodana.yaml", size = "large", **kwargs):
    """Instantiates parallel domain-sharded Qodana tests and asserts 100% disjoint coverage."""
    assigned = {}
    for shard_name, label_prefixes in shards:
        shard_targets = []
        for target in analysis_targets:
            matched = False
            for p in label_prefixes:
                if target.startswith(p):
                    matched = True
                    break
            if matched:
                if target in assigned:
                    fail(
                        "kotlin_inspect_shards: target %s matched both '%s' and '%s'" % (
                            target,
                            assigned[target],
                            shard_name,
                        ),
                    )
                assigned[target] = shard_name
                shard_targets.append(target)
        if not shard_targets:
            fail("kotlin_inspect_shards: shard '%s' matched zero targets" % shard_name)
        kotlin_inspect_test(
            name = "%s_%s_test" % (prefix, shard_name),
            analysis_targets = shard_targets,
            config = config,
            size = size,
            **kwargs,
        )
    unassigned = [t for t in analysis_targets if t not in assigned]
    if unassigned:
        fail("kotlin_inspect_shards: unassigned targets: %s" % unassigned)
