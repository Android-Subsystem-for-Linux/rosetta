"""Zero-source-change Hilt bridge rules (aggregation, component compile, feature bridge, ASM transform)."""

load("@rules_android//android:rules.bzl", "android_library")
load(
    "@rules_android//providers:providers.bzl",
    "AndroidLibraryResourceClassJarProvider",
    "AndroidLintRulesInfo",
    "AndroidNativeLibsInfo",
    "StarlarkAndroidResourcesInfo",
)
load("@rules_java//java/common:java_common.bzl", "java_common")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_java//java/common:java_plugin_info.bzl", "JavaPluginInfo")
load("@rules_java//java/common:proguard_spec_info.bzl", "ProguardSpecInfo")
load(":dex_r8.bzl", "collect_runtime_jars")
load(":ksp2.bzl", "ksp2_generate")

def _collect_compile_jars(deps):
    return depset(transitive = [d[JavaInfo].transitive_compile_time_jars for d in deps if JavaInfo in d])

def _merge_android_resources(deps):
    res_deps = [d[StarlarkAndroidResourcesInfo] for d in deps if StarlarkAndroidResourcesInfo in d]
    if not res_deps:
        return None
    packages_to_r_txts_lists = {}
    for dep in res_deps:
        for pkg, r_txts in dep.packages_to_r_txts.items():
            packages_to_r_txts_lists.setdefault(pkg, []).append(r_txts)
    return StarlarkAndroidResourcesInfo(
        direct_resources_nodes = depset(transitive = [d.direct_resources_nodes for d in res_deps], order = "preorder"),
        transitive_resources_nodes = depset(transitive = [d.transitive_resources_nodes for d in res_deps], order = "preorder"),
        transitive_assets = depset(transitive = [d.transitive_assets for d in res_deps], order = "preorder"),
        transitive_assets_symbols = depset(transitive = [d.transitive_assets_symbols for d in res_deps], order = "preorder"),
        transitive_compiled_assets = depset(transitive = [d.transitive_compiled_assets for d in res_deps], order = "preorder"),
        direct_compiled_resources = depset(transitive = [d.direct_compiled_resources for d in res_deps], order = "preorder"),
        transitive_compiled_resources = depset(transitive = [d.transitive_compiled_resources for d in res_deps], order = "preorder"),
        transitive_compiled_resources_with_public_xml = depset(transitive = [d.transitive_compiled_resources_with_public_xml for d in res_deps], order = "preorder"),
        transitive_manifests = depset(transitive = [d.transitive_manifests for d in res_deps], order = "preorder"),
        transitive_r_txts = depset(transitive = [d.transitive_r_txts for d in res_deps], order = "preorder"),
        transitive_resource_files = depset(transitive = [d.transitive_resource_files for d in res_deps], order = "preorder"),
        packages_to_r_txts = {pkg: depset(transitive = lists, order = "preorder") for pkg, lists in packages_to_r_txts_lists.items()},
        transitive_resource_apks = depset(transitive = [d.transitive_resource_apks for d in res_deps], order = "preorder"),
        package = "",
    )

def _hilt_aggregate_impl(ctx):
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + "_aggregated.srcjar")
    input_jars = collect_runtime_jars(ctx.attr.deps)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(input_jars, before_each = "--input-jar")
    args.add("--out-srcjar", out_srcjar.path)
    if ctx.attr.disable_cross_compilation_root_validation:
        args.add("--disable-cross-compilation-root-validation")

    ctx.actions.run(
        mnemonic = "HiltAggregate",
        progress_message = "Aggregating Hilt roots and deps for %{label}",
        executable = ctx.executable._hilt_aggregate,
        arguments = [args],
        inputs = input_jars,
        outputs = [out_srcjar],
    )

    return [DefaultInfo(files = depset([out_srcjar]))]

hilt_aggregate = rule(
    implementation = _hilt_aggregate_impl,
    attrs = {
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "disable_cross_compilation_root_validation": attr.bool(default = False),
        "_hilt_aggregate": attr.label(
            default = Label("//tools/hilt-bridge:hilt_aggregate"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _hilt_compile_components_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    java_toolchain = ctx.toolchains["@bazel_tools//tools/jdk:toolchain_type"].java
    android_jar_info = JavaInfo(
        output_jar = android_sdk.android_jar,
        compile_jar = android_sdk.android_jar,
        neverlink = True,
    )
    out_jar = ctx.actions.declare_file(ctx.attr.name + ".jar")
    compiled = java_common.compile(
        ctx,
        source_jars = ctx.files.srcjars,
        output = out_jar,
        deps = [d[JavaInfo] for d in ctx.attr.deps if JavaInfo in d] + [android_jar_info],
        javac_opts = ["-Xlint:none"],
        strict_deps = "OFF",
        java_toolchain = java_toolchain,
    )
    compile_jars = compiled.compile_jars.to_list()
    compile_jar = compile_jars[0] if compile_jars else out_jar

    # Expose only the generated Hilt components JAR without re-exporting untransformed compile deps.
    return [
        DefaultInfo(files = depset([out_jar])),
        JavaInfo(output_jar = out_jar, compile_jar = compile_jar),
    ]

hilt_compile_components = rule(
    implementation = _hilt_compile_components_impl,
    attrs = {
        "srcjars": attr.label_list(allow_files = [".srcjar", ".jar"], mandatory = True),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
    },
    fragments = ["java"],
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
        "@bazel_tools//tools/jdk:toolchain_type",
    ],
)

def _build_feature_bridge_args(ctx, feature_jars, base_jars, classpath_jars, out_srcjar, out_service_jar):
    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(feature_jars, before_each = "--input-jar")
    args.add_all(base_jars, before_each = "--base-jar")
    args.add_all(classpath_jars, before_each = "--classpath-jar")
    args.add_all(ctx.attr.bridge_annotations, before_each = "--bridge-annotation")
    args.add_all(ctx.attr.base_entry_points, before_each = "--base-entry-point")
    args.add("--package", ctx.attr.package)
    args.add("--name", ctx.attr.bridge_name)
    args.add("--contributor-interface", ctx.attr.contributor_interface)
    args.add("--context-class", ctx.attr.context_class)
    args.add("--viewmodel-context-class", ctx.attr.viewmodel_context_class)
    args.add("--out-srcjar", out_srcjar.path)
    args.add("--out-service-jar", out_service_jar.path)
    return args

def _hilt_feature_bridge_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    java_toolchain = ctx.toolchains["@bazel_tools//tools/jdk:toolchain_type"].java

    excluded_jars = {
        jar: True
        for jar in collect_runtime_jars(ctx.attr.base_deps + ctx.attr.deps).to_list()
    }
    feature_jars = [
        jar
        for jar in collect_runtime_jars(ctx.attr.feature_deps).to_list()
        if jar not in excluded_jars
    ]
    base_jars = _collect_compile_jars(ctx.attr.base_deps)
    all_deps = ctx.attr.feature_deps + ctx.attr.base_deps + ctx.attr.deps
    classpath_jars = depset(
        direct = [android_sdk.android_jar],
        transitive = [_collect_compile_jars(all_deps)],
    )

    out_srcjar = ctx.actions.declare_file(ctx.attr.name + "_bridge.srcjar")
    out_service_jar = ctx.actions.declare_file(ctx.attr.name + "_services.jar")
    out_jar = ctx.actions.declare_file(ctx.attr.name + ".jar")
    args = _build_feature_bridge_args(
        ctx,
        feature_jars,
        base_jars,
        classpath_jars,
        out_srcjar,
        out_service_jar,
    )
    ctx.actions.run(
        mnemonic = "HiltFeatureBridgeGen",
        progress_message = "Generating Split Hilt component bridge for %{label}",
        executable = ctx.executable._hilt_feature_bridge,
        arguments = [args],
        inputs = depset(direct = feature_jars, transitive = [base_jars, classpath_jars]),
        outputs = [out_srcjar, out_service_jar],
    )

    android_jar_info = JavaInfo(
        output_jar = android_sdk.android_jar,
        compile_jar = android_sdk.android_jar,
        neverlink = True,
    )
    compiled = java_common.compile(
        ctx,
        source_jars = [out_srcjar],
        output = out_jar,
        deps = [d[JavaInfo] for d in all_deps if JavaInfo in d] + [android_jar_info],
        plugins = [ctx.attr._dagger_compiler_plugin[JavaPluginInfo]],
        javac_opts = ["-Xlint:none", "-Adagger.fastInit=enabled"],
        strict_deps = "OFF",
        java_toolchain = java_toolchain,
    )
    compile_jars = compiled.compile_jars.to_list()
    compile_jar = compile_jars[0] if compile_jars else out_jar
    bridge_classpath_deps = [d[JavaInfo] for d in ctx.attr.base_deps + ctx.attr.deps if JavaInfo in d]
    bridge_info = java_common.merge([
        JavaInfo(output_jar = out_jar, compile_jar = compile_jar, deps = bridge_classpath_deps),
        JavaInfo(output_jar = out_service_jar, compile_jar = out_service_jar),
    ])
    return [
        DefaultInfo(files = depset([out_jar, out_service_jar])),
        OutputGroupInfo(srcjar = depset([out_srcjar]), service_jar = depset([out_service_jar])),
        bridge_info,
    ]

hilt_feature_bridge = rule(
    implementation = _hilt_feature_bridge_impl,
    attrs = {
        "package": attr.string(mandatory = True),
        "bridge_name": attr.string(mandatory = True),
        "feature_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "base_deps": attr.label_list(providers = [JavaInfo]),
        "deps": attr.label_list(providers = [JavaInfo]),
        "bridge_annotations": attr.string_list(),
        "base_entry_points": attr.string_list(),
        "contributor_interface": attr.string(mandatory = True),
        "context_class": attr.string(mandatory = True),
        "viewmodel_context_class": attr.string(mandatory = True),
        "_hilt_feature_bridge": attr.label(
            default = Label("//tools/hilt-bridge:hilt_feature_bridge"),
            executable = True,
            cfg = "exec",
        ),
        "_dagger_compiler_plugin": attr.label(
            default = Label("//tools/hilt-bridge:dagger_compiler_plugin"),
            providers = [JavaPluginInfo],
            cfg = "exec",
        ),
    },
    fragments = ["java"],
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
        "@bazel_tools//tools/jdk:toolchain_type",
    ],
)

def _collect_forwarded_android_providers(ctx):
    providers = [
        ProguardSpecInfo(
            depset(
                transitive = [
                    d[ProguardSpecInfo].specs
                    for d in ctx.attr.transform_deps + ctx.attr.deps
                    if ProguardSpecInfo in d
                ],
            ),
        ),
    ]
    native_libs = [d[AndroidNativeLibsInfo].native_libs for d in ctx.attr.deps if AndroidNativeLibsInfo in d]
    if native_libs:
        providers.append(AndroidNativeLibsInfo(native_libs = depset(transitive = native_libs)))
    resource_jars = [
        d[AndroidLibraryResourceClassJarProvider].jars
        for d in ctx.attr.deps
        if AndroidLibraryResourceClassJarProvider in d
    ]
    if resource_jars:
        providers.append(AndroidLibraryResourceClassJarProvider(jars = depset(transitive = resource_jars)))
    lint_jars = [d[AndroidLintRulesInfo].lint_jars for d in ctx.attr.deps if AndroidLintRulesInfo in d]
    if lint_jars:
        providers.append(AndroidLintRulesInfo(lint_jars = depset(transitive = lint_jars)))
    merged_resources = _merge_android_resources(ctx.attr.deps)
    if merged_resources != None:
        providers.append(merged_resources)
    return providers

def _hilt_transform_impl(ctx):
    out_jar = ctx.actions.declare_file(ctx.attr.name + "_transformed.jar")
    direct_jars = []
    direct_compile_jars = []
    for dep in ctx.attr.transform_deps:
        direct_jars.extend(dep[JavaInfo].runtime_output_jars)
        direct_compile_jars.extend(dep[JavaInfo].compile_jars.to_list())

    classpath_jars = _collect_compile_jars(ctx.attr.deps)
    abi_input_jar = direct_compile_jars[0] if len(direct_compile_jars) == 1 else None
    out_abi_jar = ctx.actions.declare_file(ctx.attr.name + "_transformed.abi.jar") if abi_input_jar else None

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(direct_jars, before_each = "--input-jar")
    args.add_all(classpath_jars, before_each = "--classpath-jar")
    args.add("--out-jar", out_jar.path)
    if abi_input_jar:
        args.add("--abi-input-jar", abi_input_jar.path)
        args.add("--abi-out-jar", out_abi_jar.path)
    if ctx.attr.feature_injector_hook:
        args.add("--feature-injector-hook", ctx.attr.feature_injector_hook)
    if ctx.attr.feature_viewmodel_factory_hook:
        args.add("--feature-viewmodel-factory-hook", ctx.attr.feature_viewmodel_factory_hook)

    direct_inputs = direct_jars + ([abi_input_jar] if abi_input_jar else [])
    outputs = [out_jar] + ([out_abi_jar] if out_abi_jar else [])
    ctx.actions.run(
        mnemonic = "HiltTransform",
        progress_message = "Transforming Hilt entry-point bytecode for %{label}",
        executable = ctx.executable._hilt_transform,
        arguments = [args],
        inputs = depset(direct = direct_inputs, transitive = [classpath_jars]),
        outputs = outputs,
    )

    # Preserve Kotlin inline bodies & private-body stripping from the upstream ABI JAR while
    # keeping @HiltAndroidApp/@AndroidEntryPoint superclasses rewritten to Hilt_*.
    compile_jar = out_abi_jar if out_abi_jar else out_jar
    passthrough_deps = [d[JavaInfo] for d in ctx.attr.deps if JavaInfo in d]
    java_info = JavaInfo(
        output_jar = out_jar,
        compile_jar = compile_jar,
        deps = passthrough_deps,
    )
    return [DefaultInfo(files = depset([out_jar])), java_info] + _collect_forwarded_android_providers(ctx)

hilt_transform = rule(
    implementation = _hilt_transform_impl,
    attrs = {
        "transform_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "deps": attr.label_list(providers = [JavaInfo]),
        "feature_injector_hook": attr.string(),
        "feature_viewmodel_factory_hook": attr.string(),
        "_hilt_transform": attr.label(
            default = Label("//tools/hilt-bridge:hilt_transform"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def hilt_base_app(
        name,
        impl,
        deps,
        module_name = None,
        feature_viewmodel_factory_hook = None,
        ksp_options = None,
        disable_cross_compilation_root_validation = False,
        testonly = False,
        visibility = None):
    """Aggregates base Hilt metadata, compiles root components via KSP2, and transforms entry points."""
    agg_name = name + "_hilt_agg"
    components_ksp_name = name + "_hilt_components_ksp"
    components_ksp_java_name = name + "_hilt_components_ksp_java"
    components_name = name + "_hilt_components"

    merged_deps = [impl] + deps
    options = {
        "dagger.fastInit": "enabled",
        "dagger.hilt.android.internal.disableAndroidSuperclassValidation": "true",
        "dagger.hilt.android.internal.projectType": "APP",
        "dagger.hilt.internal.useAggregatingRootProcessor": "false",
    }
    if ksp_options:
        options.update(ksp_options)

    hilt_aggregate(
        name = agg_name,
        disable_cross_compilation_root_validation = disable_cross_compilation_root_validation,
        testonly = testonly,
        deps = merged_deps,
    )
    ksp2_generate(
        name = components_ksp_name,
        module_name = module_name or components_name,
        options = options,
        plugins = ["@build_tools_maven//:com_google_dagger_hilt_compiler"],
        srcjars = [":" + agg_name],
        testonly = testonly,
        deps = merged_deps,
    )
    native.filegroup(
        name = components_ksp_java_name,
        output_group = "java_srcjar",
        srcs = [":" + components_ksp_name],
        testonly = testonly,
    )
    hilt_compile_components(
        name = components_name,
        srcjars = [":" + agg_name, ":" + components_ksp_java_name],
        testonly = testonly,
        deps = merged_deps,
    )
    hilt_transform(
        name = name,
        feature_viewmodel_factory_hook = feature_viewmodel_factory_hook,
        testonly = testonly,
        transform_deps = [impl],
        visibility = visibility,
        deps = [":" + components_name] + deps,
    )

def hilt_feature_module(
        name,
        impl,
        package,
        bridge_name,
        base_deps,
        contributor_interface,
        context_class,
        viewmodel_context_class,
        feature_injector_hook,
        feature_viewmodel_factory_hook,
        bridge_annotations = [],
        base_entry_points = [],
        feature_deps = [],
        bridge_deps = [],
        deps = [],
        custom_package = None,
        extra_exports = [],
        testonly = False,
        visibility = None):
    """Generates a Split APK Dagger bridge, transforms entry points, and optionally exports an android_library."""
    bridge_target = name + "_hilt_bridge"
    transformed_target = name + "_transformed"
    hilt_feature_bridge(
        name = bridge_target,
        base_deps = base_deps,
        base_entry_points = base_entry_points,
        bridge_annotations = bridge_annotations,
        bridge_name = bridge_name,
        context_class = context_class,
        contributor_interface = contributor_interface,
        feature_deps = [impl] + feature_deps,
        package = package,
        testonly = testonly,
        viewmodel_context_class = viewmodel_context_class,
        deps = bridge_deps,
    )
    hilt_transform(
        name = transformed_target,
        feature_injector_hook = feature_injector_hook,
        feature_viewmodel_factory_hook = feature_viewmodel_factory_hook,
        testonly = testonly,
        transform_deps = [impl],
        visibility = visibility if custom_package == None else None,
        deps = [":" + bridge_target] + extra_exports + deps,
    )
    if custom_package != None:
        android_library(
            name = name,
            custom_package = custom_package,
            exports = [":" + bridge_target, ":" + transformed_target] + extra_exports + deps,
            testonly = testonly,
            visibility = visibility,
        )
