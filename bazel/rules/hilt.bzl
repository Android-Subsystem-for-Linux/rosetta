"""Zero-source-change Hilt bridge rules (aggregation, component compile, ASM superclass transform)."""

load("@rules_java//java/common:java_common.bzl", "java_common")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")

def _hilt_aggregate_impl(ctx):
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + "_aggregated.srcjar")

    jar_sets = []
    for dep in ctx.attr.deps:
        if JavaInfo in dep:
            jar_sets.append(dep[JavaInfo].transitive_runtime_jars)
    input_jars = depset(transitive = jar_sets)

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

def _hilt_transform_impl(ctx):
    out_jar = ctx.actions.declare_file(ctx.attr.name + "_transformed.jar")

    direct_jars = []
    for dep in ctx.attr.transform_deps:
        for jar in dep[JavaInfo].runtime_output_jars:
            direct_jars.append(jar)

    classpath_jars = []
    for dep in ctx.attr.deps:
        if JavaInfo in dep:
            for jar in dep[JavaInfo].runtime_output_jars:
                classpath_jars.append(jar)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add_all(direct_jars, before_each = "--input-jar")
    args.add_all(classpath_jars, before_each = "--classpath-jar")
    args.add("--out-jar", out_jar.path)

    ctx.actions.run(
        mnemonic = "HiltTransform",
        progress_message = "Transforming Hilt entry-point bytecode for %{label}",
        executable = ctx.executable._hilt_transform,
        arguments = [args],
        inputs = depset(direct_jars + classpath_jars),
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
        "_hilt_transform": attr.label(
            default = Label("//tools/hilt-bridge:hilt_transform"),
            executable = True,
            cfg = "exec",
        ),
    },
)
