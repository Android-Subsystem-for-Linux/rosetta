"""High-level Kotlin Android library macro unifying AIDL, KSP2, Hilt ASM transform, exports_manifest, Lint, and ktlint."""

load("@rules_android//android:rules.bzl", "android_library")
load("@rules_java//java:defs.bzl", "java_import")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load(":aidl.bzl", "aidl_srcjar")
load(":android_lint.bzl", "android_lint_test", "ktlint_test")
load(":fgs_manifest.bzl", "encode_service_fgs_tags")
load(":hilt.bzl", "hilt_transform")
load(":kotlin_analysis.bzl", "kotlin_analysis_target")
load(":ksp2.bzl", "ksp2_generate")

def kt_android_module(
        name,
        srcs,
        custom_package,
        manifest = "src/main/AndroidManifest.xml",
        resource_files = [],
        proguard_specs = [],
        idl_srcs = [],
        idl_import_root = None,
        idl_parcelables = [],
        idl_deps = [],
        extra_srcjars = [],
        extra_generated_srcs = [],
        deps = [],
        exports = [],
        ksp_plugins = [],
        ksp_options = {},
        ksp_extra_manifest_option = None,
        enable_hilt = False,
        enable_compose = False,
        enable_parcelize = False,
        enable_serialization = False,
        enable_lint = True,
        enable_ktlint = True,
        lint_test_srcs = [],
        lint_config = None,
        lint_disabled_issues = [],
        service_fgs_types = {},
        visibility = None):
    """Defines an Android Kotlin module with full KSP2, Hilt, AIDL, manifest export, Lint, and ktlint support."""
    compile_deps = list(deps)
    exported_deps = list(exports)
    if enable_hilt:
        hilt_runtime = "@android_maven//:com_google_dagger_hilt_android"
        if hilt_runtime not in compile_deps:
            compile_deps.append(hilt_runtime)
    if enable_parcelize:
        parcelize_rt = "@android_maven//:org_jetbrains_kotlin_kotlin_parcelize_runtime"
        if parcelize_rt not in compile_deps:
            compile_deps.append(parcelize_rt)
    manifest_deps = []
    manifest_kwargs = {"manifest": manifest, "exports_manifest": 1} if manifest else {}

    res_name = None
    if enable_hilt:
        res_name = name + "_res"
        android_library(
            name = res_name,
            custom_package = custom_package,
            proguard_specs = proguard_specs,
            resource_files = resource_files,
            **manifest_kwargs,
        )
        compile_deps.append(":" + res_name)

    all_srcjars = list(extra_srcjars)
    if idl_srcs:
        aidl_target = name + "_aidl"
        aidl_srcjar(
            name = aidl_target,
            import_root = idl_import_root or "src/main/aidl",
            parcelables = idl_parcelables,
            srcs = idl_srcs,
            deps = idl_deps,
        )
        all_srcjars.append(":" + aidl_target)

    all_ksp_plugins = list(ksp_plugins)
    all_ksp_options = dict(ksp_options)
    if enable_hilt:
        hilt_compiler = "@build_tools_maven//:com_google_dagger_hilt_compiler"
        if hilt_compiler not in all_ksp_plugins:
            all_ksp_plugins.append(hilt_compiler)
        all_ksp_options.setdefault("dagger.fastInit", "enabled")
        all_ksp_options.setdefault("dagger.hilt.android.internal.disableAndroidSuperclassValidation", "true")
        all_ksp_options.setdefault("dagger.hilt.android.internal.projectType", "LIBRARY")
        all_ksp_options.setdefault("dagger.hilt.internal.useAggregatingRootProcessor", "false")

    compile_srcs = list(srcs) + list(extra_generated_srcs)
    res_jar_dep = None
    if all_ksp_plugins:
        ksp_name = name + "_ksp"
        extra_outputs = {}
        if ksp_extra_manifest_option:
            extra_outputs[ksp_extra_manifest_option] = name + "_generated_manifest.xml"

        ksp2_generate(
            name = ksp_name,
            srcs = srcs,
            extra_outputs = extra_outputs,
            module_name = name,
            options = all_ksp_options,
            plugins = all_ksp_plugins,
            srcjars = all_srcjars,
            deps = compile_deps,
        )
        native.filegroup(name = ksp_name + "_kt", srcs = [":" + ksp_name], output_group = "kt_srcjar")
        native.filegroup(name = ksp_name + "_java", srcs = [":" + ksp_name], output_group = "java_srcjar")
        native.filegroup(name = ksp_name + "_res", srcs = [":" + ksp_name], output_group = "res_jar")

        res_jar_dep = ":" + ksp_name + "_resources"
        java_import(name = ksp_name + "_resources", jars = [":" + ksp_name + "_res"])
        compile_srcs.extend([":" + ksp_name + "_kt", ":" + ksp_name + "_java"])
        compile_deps.append(res_jar_dep)
        exported_deps.append(res_jar_dep)

        if ksp_extra_manifest_option:
            gen_mf = ksp_name + "_manifest_xml"
            gen_mf_lib = ksp_name + "_manifest_lib"
            native.filegroup(
                name = gen_mf,
                srcs = [":" + ksp_name],
                output_group = ksp_extra_manifest_option.replace(".", "_"),
            )
            android_library(
                name = gen_mf_lib,
                custom_package = custom_package + ".generated_manifest",
                exports_manifest = True,
                manifest = ":" + gen_mf,
            )
            manifest_deps.append(":" + gen_mf_lib)

    plugins = []
    if enable_compose:
        plugins.append("//bazel/toolchains/kotlin:compose_plugin")
    if enable_parcelize:
        plugins.append("//bazel/toolchains/kotlin:parcelize_plugin")
    if enable_serialization:
        plugins.append("//bazel/toolchains/kotlin:serialization_plugin")

    fgs_tags = encode_service_fgs_tags(service_fgs_types)
    analysis_target = name
    if enable_hilt:
        impl_name = name + "_impl"
        analysis_target = impl_name
        transformed_name = name + "_transformed"
        kt_android_library(
            name = impl_name,
            srcs = compile_srcs + all_srcjars,
            custom_package = custom_package + ".impl",
            plugins = plugins,
            deps = compile_deps,
        )
        hilt_transform(
            name = transformed_name,
            transform_deps = [":" + impl_name],
            deps = compile_deps,
        )
        android_library(
            name = name,
            custom_package = custom_package + ".api",
            tags = fgs_tags,
            visibility = visibility,
            exports = [":" + transformed_name, ":" + res_name] + manifest_deps + exported_deps,
        )
    else:
        kt_android_library(
            name = name,
            srcs = compile_srcs + all_srcjars,
            custom_package = custom_package,
            exports = exported_deps,
            plugins = plugins,
            proguard_specs = proguard_specs,
            resource_files = resource_files,
            tags = fgs_tags,
            visibility = visibility,
            deps = compile_deps + manifest_deps,
            **manifest_kwargs,
        )

    if enable_lint:
        lint_kwargs = {"manifest": manifest} if manifest else {}
        android_lint_test(
            name = name + "_lint_test",
            srcs = srcs,
            disabled_issues = lint_disabled_issues,
            library = True,
            lint_config = lint_config,
            resource_files = resource_files,
            test_srcs = lint_test_srcs,
            deps = [":" + name] + compile_deps,
            **lint_kwargs,
        )

    kt_srcs = [s for s in srcs if s.endswith(".kt")]
    if kt_srcs:
        kotlin_analysis_target(
            name = name + "_kotlin_analysis",
            targets = [":" + analysis_target],
        )
    if enable_ktlint and kt_srcs:
        ktlint_test(
            name = name + "_ktlint_test",
            srcs = kt_srcs,
        )
