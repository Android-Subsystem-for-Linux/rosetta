"""Hermetic KSP2 bridge rule supporting multi-round processing, extra outputs, and persistent workers."""

load("@rules_java//java:defs.bzl", "java_import")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load("//bazel/toolchains:android_versions.bzl", "KOTLIN_JVM_TARGET", "KOTLIN_LANGUAGE_VERSION")
load(":dex_r8.bzl", "collect_runtime_jars")

def _ksp2_generate_impl(ctx):
    kt_srcjar = ctx.actions.declare_file(ctx.attr.name + "_kt.srcjar")
    java_srcjar = ctx.actions.declare_file(ctx.attr.name + "_java.srcjar")
    res_jar = ctx.actions.declare_file(ctx.attr.name + "_res.jar")

    extra_output_files = {}
    outputs = [kt_srcjar, java_srcjar, res_jar]
    for opt_key, filename in ctx.attr.extra_outputs.items():
        f = ctx.actions.declare_file(filename)
        extra_output_files[opt_key] = f
        outputs.append(f)

    cp_sets = []
    for dep in ctx.attr.deps:
        if JavaInfo in dep:
            cp_sets.append(dep[JavaInfo].transitive_compile_time_jars)
            cp_sets.append(dep[JavaInfo].compile_jars)
    if ctx.attr.android:
        android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
        cp_sets.append(depset([android_sdk.android_jar]))
    cp_sets.append(depset(ctx.files._kotlin_stdlib))
    cp_files = depset(transitive = cp_sets)

    proc_files = collect_runtime_jars(ctx.attr.plugins)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")

    args.add("--module-name", ctx.attr.module_name or ctx.attr.name)
    args.add("--jvm-target", ctx.attr.jvm_target)
    args.add("--language-version", ctx.attr.language_version)
    args.add("--api-version", ctx.attr.api_version)
    args.add_all(ctx.files.srcs, before_each = "--src")
    args.add_all(ctx.files.srcjars, before_each = "--srcjar")
    args.add_all(cp_files, before_each = "--cp")
    args.add_all(proc_files, before_each = "--processor-cp")

    for k in sorted(ctx.attr.options.keys()):
        args.add("--option", "%s=%s" % (k, ctx.attr.options[k]))
    for k in sorted(extra_output_files.keys()):
        args.add("--option", "%s=%s" % (k, extra_output_files[k].path))

    args.add("--out-kt-srcjar", kt_srcjar.path)
    args.add("--out-java-srcjar", java_srcjar.path)
    args.add("--out-res-jar", res_jar.path)

    exec_reqs = {
        "supports-workers": "1",
        "requires-worker-protocol": "json",
        "worker-key-mnemonic": "Ksp2Generate",
    }

    ctx.actions.run(
        mnemonic = "Ksp2Generate",
        progress_message = "Running KSP2 on %{label}",
        executable = ctx.executable._ksp2_bridge,
        arguments = [args],
        inputs = depset(
            ctx.files.srcs + ctx.files.srcjars,
            transitive = [cp_files, proc_files],
        ),
        outputs = outputs,
        execution_requirements = exec_reqs,
    )

    output_groups = {
        "kt_srcjar": depset([kt_srcjar]),
        "java_srcjar": depset([java_srcjar]),
        "res_jar": depset([res_jar]),
    }
    for opt_key, f in extra_output_files.items():
        output_groups[opt_key.replace(".", "_")] = depset([f])

    return [
        DefaultInfo(files = depset([kt_srcjar, java_srcjar])),
        OutputGroupInfo(**output_groups),
    ]

ksp2_generate = rule(
    implementation = _ksp2_generate_impl,
    attrs = {
        "srcs": attr.label_list(allow_files = [".kt", ".java"]),
        "srcjars": attr.label_list(allow_files = [".srcjar", ".jar", ".zip"]),
        "deps": attr.label_list(providers = [JavaInfo]),
        "plugins": attr.label_list(providers = [JavaInfo], mandatory = True, cfg = "exec"),
        "options": attr.string_dict(),
        "extra_outputs": attr.string_dict(),
        "module_name": attr.string(),
        "jvm_target": attr.string(default = KOTLIN_JVM_TARGET),
        "language_version": attr.string(default = KOTLIN_LANGUAGE_VERSION),
        "api_version": attr.string(default = KOTLIN_LANGUAGE_VERSION),
        "android": attr.bool(default = True),
        "_kotlin_stdlib": attr.label(
            default = Label("@android_maven//:org_jetbrains_kotlin_kotlin_stdlib"),
            allow_files = True,
        ),
        "_ksp2_bridge": attr.label(
            default = Label("//tools/ksp2-bridge:ksp2_bridge"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def ksp2_kt_android_library(
        name,
        srcs,
        custom_package,
        ksp_plugins,
        ksp_options = {},
        ksp_module_name = None,
        ksp_deps = None,
        kotlin_plugins = [],
        deps = [],
        visibility = None):
    """Runs KSP2 code generation, wraps its resource JAR, and compiles a kt_android_library."""
    ksp_name = name + "_ksp"
    ksp2_generate(
        name = ksp_name,
        srcs = srcs,
        module_name = ksp_module_name or name,
        options = ksp_options,
        plugins = ksp_plugins,
        deps = deps if ksp_deps == None else ksp_deps,
    )
    native.filegroup(name = ksp_name + "_kt", srcs = [":" + ksp_name], output_group = "kt_srcjar")
    native.filegroup(name = ksp_name + "_java", srcs = [":" + ksp_name], output_group = "java_srcjar")
    native.filegroup(name = ksp_name + "_res", srcs = [":" + ksp_name], output_group = "res_jar")
    java_import(name = ksp_name + "_resources", jars = [":" + ksp_name + "_res"])
    kt_android_library(
        name = name,
        srcs = srcs + [
            ":" + ksp_name + "_java",
            ":" + ksp_name + "_kt",
        ],
        custom_package = custom_package,
        plugins = kotlin_plugins,
        visibility = visibility,
        deps = [":" + ksp_name + "_resources"] + deps,
    )
