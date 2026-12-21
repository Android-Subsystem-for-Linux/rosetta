"""Zero-source-change Hilt bridge rules (aggregation, component compile, feature bridge, ASM transform)."""

load("@rules_java//java/common:java_common.bzl", "java_common")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_java//java/common:java_plugin_info.bzl", "JavaPluginInfo")
load(":dex_r8.bzl", "collect_runtime_jars")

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
    java_common.compile(
        ctx,
        source_jars = ctx.files.srcjars,
        output = out_jar,
        deps = [d[JavaInfo] for d in ctx.attr.deps if JavaInfo in d] + [android_jar_info],
        javac_opts = ["-Xlint:none"],
        strict_deps = "OFF",
        java_toolchain = java_toolchain,
    )

    # Expose only the generated Hilt components JAR without re-exporting untransformed compile deps.
    return [
        DefaultInfo(files = depset([out_jar])),
        JavaInfo(output_jar = out_jar, compile_jar = out_jar),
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
    all_deps = ctx.attr.feature_deps + ctx.attr.base_deps + ctx.attr.deps
    classpath_jars = depset(
        direct = [android_sdk.android_jar],
        transitive = [collect_runtime_jars(all_deps)],
    )

    out_srcjar = ctx.actions.declare_file(ctx.attr.name + "_bridge.srcjar")
    out_service_jar = ctx.actions.declare_file(ctx.attr.name + "_services.jar")
    out_jar = ctx.actions.declare_file(ctx.attr.name + ".jar")

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(feature_jars, before_each = "--input-jar")
    args.add_all(classpath_jars, before_each = "--classpath-jar")
    args.add_all(ctx.attr.base_entry_points, before_each = "--base-entry-point")
    args.add("--package", ctx.attr.package)
    args.add("--name", ctx.attr.bridge_name)
    args.add("--contributor-interface", ctx.attr.contributor_interface)
    args.add("--context-class", ctx.attr.context_class)
    args.add("--viewmodel-context-class", ctx.attr.viewmodel_context_class)
    args.add("--out-srcjar", out_srcjar.path)
    args.add("--out-service-jar", out_service_jar.path)

    ctx.actions.run(
        mnemonic = "HiltFeatureBridgeGen",
        progress_message = "Generating Split Hilt component bridge for %{label}",
        executable = ctx.executable._hilt_feature_bridge,
        arguments = [args],
        inputs = depset(direct = feature_jars, transitive = [classpath_jars]),
        outputs = [out_srcjar, out_service_jar],
    )

    android_jar_info = JavaInfo(
        output_jar = android_sdk.android_jar,
        compile_jar = android_sdk.android_jar,
        neverlink = True,
    )
    java_common.compile(
        ctx,
        source_jars = [out_srcjar],
        output = out_jar,
        deps = [d[JavaInfo] for d in all_deps if JavaInfo in d] + [android_jar_info],
        plugins = [ctx.attr._dagger_compiler_plugin[JavaPluginInfo]],
        javac_opts = [
            "-Xlint:none",
            "-Adagger.fastInit=enabled",
        ],
        strict_deps = "OFF",
        java_toolchain = java_toolchain,
    )

    # Expose the compiled Split bridge JAR and its SPI service JAR with base_deps/deps on the
    # compile classpath (for Android desugaring) without re-exporting untransformed feature_deps.
    bridge_classpath_deps = [d[JavaInfo] for d in ctx.attr.base_deps + ctx.attr.deps if JavaInfo in d]
    bridge_info = java_common.merge([
        JavaInfo(output_jar = out_jar, compile_jar = out_jar, deps = bridge_classpath_deps),
        JavaInfo(output_jar = out_service_jar, compile_jar = out_service_jar),
    ])
    return [
        DefaultInfo(files = depset([out_jar, out_service_jar])),
        OutputGroupInfo(
            srcjar = depset([out_srcjar]),
            service_jar = depset([out_service_jar]),
        ),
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

def _hilt_transform_impl(ctx):
    out_jar = ctx.actions.declare_file(ctx.attr.name + "_transformed.jar")

    direct_jars = []
    for dep in ctx.attr.transform_deps:
        for jar in dep[JavaInfo].runtime_output_jars:
            direct_jars.append(jar)

    classpath_jars = collect_runtime_jars(ctx.attr.deps)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(direct_jars, before_each = "--input-jar")
    args.add_all(classpath_jars, before_each = "--classpath-jar")
    args.add("--out-jar", out_jar.path)
    if ctx.attr.feature_injector_hook:
        args.add("--feature-injector-hook", ctx.attr.feature_injector_hook)
    if ctx.attr.feature_viewmodel_factory_hook:
        args.add("--feature-viewmodel-factory-hook", ctx.attr.feature_viewmodel_factory_hook)

    ctx.actions.run(
        mnemonic = "HiltTransform",
        progress_message = "Transforming Hilt entry-point bytecode for %{label}",
        executable = ctx.executable._hilt_transform,
        arguments = [args],
        inputs = depset(direct = direct_jars, transitive = [classpath_jars]),
        outputs = [out_jar],
    )

    passthrough_deps = [d[JavaInfo] for d in ctx.attr.deps if JavaInfo in d]
    java_info = JavaInfo(
        output_jar = out_jar,
        compile_jar = out_jar,
        deps = passthrough_deps,
    )
    return [
        DefaultInfo(files = depset([out_jar])),
        java_info,
    ]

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
