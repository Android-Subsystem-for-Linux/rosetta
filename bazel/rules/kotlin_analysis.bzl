"""Shared Kotlin analysis input metadata for whole-repo inspection and unused-symbol gates."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_kotlin//src/main/starlark/core/compile:common.bzl", "KtJvmInfo")
load("@rules_kotlin//src/main/starlark/core/plugin:providers.bzl", "KtCompilerPluginInfo")

KotlinAnalysisInputsInfo = provider(
    doc = "Handwritten Kotlin analysis inputs exported for whole-repo Qodana and unused-symbol gates.",
    fields = [
        "module_id",
        "is_test",
        "srcs",
        "classpath",
        "plugins",
        "friends",
        "self_jars",
        "compiled_jars",
        "resource_jars",
    ],
)

_TargetMetadataInfo = provider(
    doc = "Kotlin compiler plugins, generated dep jars, resource jars, and testonly flag from a target.",
    fields = ["plugins", "generated_jars", "resource_jars", "is_test"],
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
    is_test = bool(getattr(ctx.rule.attr, "testonly", False)) or ctx.rule.kind.endswith("_test")
    return [_TargetMetadataInfo(
        plugins = plugins,
        generated_jars = depset(gen_jars),
        resource_jars = depset(res_jars),
        is_test = is_test,
    )]

_target_metadata = aspect(implementation = _target_metadata_impl)

def _kotlin_analysis_target_impl(ctx):
    srcs = []
    plugins = []
    compiled_jars = []
    generated_jar_sets = []
    resource_jar_sets = []
    self_jars = []
    is_test = False
    for target in ctx.attr.targets:
        srcs.extend([f for f in target[KtJvmInfo].srcs if f.is_source and f.extension == "kt"])
        meta = target[_TargetMetadataInfo]
        plugins.extend(meta.plugins)
        is_test = is_test or meta.is_test
        compiled_jars.extend(target[JavaInfo].runtime_output_jars)
        generated_jar_sets.append(meta.generated_jars)
        resource_jar_sets.append(meta.resource_jars)
        self_jars.extend(target[JavaInfo].runtime_output_jars)
        for out in target[JavaInfo].java_outputs:
            if out.class_jar:
                self_jars.append(out.class_jar)
            if out.compile_jar:
                self_jars.append(out.compile_jar)

    cp = depset(ctx.files._stdlib, transitive = [
        dep[JavaInfo].transitive_compile_time_jars
        for dep in ctx.attr.targets
    ])
    friends = depset(
        compiled_jars,
        transitive = [t[KtJvmInfo].module_jars for t in ctx.attr.targets] + [
            t[JavaInfo].compile_jars
            for t in ctx.attr.targets
        ],
    )
    pkg_part = ctx.label.package.replace("/", "_") if ctx.label.package else "root"
    module_id = pkg_part + "__" + ctx.label.name

    return [
        KotlinAnalysisInputsInfo(
            module_id = module_id,
            is_test = is_test,
            srcs = srcs,
            classpath = cp,
            plugins = plugins,
            friends = friends,
            self_jars = depset(self_jars),
            compiled_jars = depset(compiled_jars, transitive = generated_jar_sets),
            resource_jars = depset(transitive = resource_jar_sets),
        ),
    ]

_kotlin_analysis_target = rule(
    implementation = _kotlin_analysis_target_impl,
    attrs = {
        "targets": attr.label_list(mandatory = True, providers = [JavaInfo, KtJvmInfo], aspects = [_target_metadata]),
        "_stdlib": attr.label(default = Label("@android_maven//:org_jetbrains_kotlin_kotlin_stdlib")),
    },
)

def kotlin_analysis_target(name, visibility = None, testonly = True, **kwargs):
    _kotlin_analysis_target(
        name = name,
        testonly = testonly,
        visibility = visibility or ["//bazel/lint:__pkg__"],
        **kwargs,
    )
