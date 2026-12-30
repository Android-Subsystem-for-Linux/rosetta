"""Hermetic Android Lint and ktlint test rules."""

load("@rules_android//providers:providers.bzl", "AndroidLintRulesInfo")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_COMPILE_SDK", "ANDROID_MIN_SDK", "ANDROID_TARGET_SDK")
load(":starlark_utils.bzl", "extract_res_root")

_DEFAULT_DISABLED_ISSUES = [
    # Nested Kotlin callbacks intentionally access private members. Widening their
    # visibility to avoid synthetic accessors breaks encapsulation.
    "SyntheticAccessor",
    "ChromeOsAbiSupport",
    "GradleDependency",
    "NewerVersionAvailable",
    "AndroidGradlePluginVersion",
    "OldTargetApi",
    "MissingVersion",
]

_DEFAULT_ENABLED_ISSUES = [
    "DefaultLocale",
    "StopShip",
    "UnusedIds",
]

def _android_lint_test_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    sdk_extras = ctx.toolchains["//bazel/toolchains/android_sdk:extras_toolchain_type"].extras
    cp_sets = [depset([android_sdk.android_jar] + ctx.files._kotlin_stdlib)]
    lint_jar_sets = [depset(ctx.attr._policy_checks[JavaInfo].runtime_output_jars)]
    for d in ctx.attr.deps:
        if JavaInfo in d:
            cp_sets.append(d[JavaInfo].transitive_compile_time_jars)
        if AndroidLintRulesInfo in d:
            lint_jar_sets.append(d[AndroidLintRulesInfo].lint_jars)
    cp_files = depset(transitive = cp_sets)
    lint_jars = depset(transitive = lint_jar_sets)

    res_dirs = []
    seen_res = {}
    for rf in ctx.files.resource_files:
        rdir = extract_res_root(rf.short_path)
        if rdir != None and rdir not in seen_res:
            seen_res[rdir] = True
            res_dirs.append(rdir)

    params = [
        "--name",
        ctx.attr.name,
        "--module-dir",
        ctx.label.package or ".",
        "--compile-sdk",
        str(ctx.attr.compile_sdk),
        "--min-sdk",
        str(ctx.attr.min_sdk),
        "--target-sdk",
        str(ctx.attr.target_sdk),
        "--library",
        "true" if ctx.attr.library else "false",
        "--werror",
        "true" if ctx.attr.werror else "false",
        "--android-jar",
        android_sdk.android_jar.short_path,
    ]
    for issue in _DEFAULT_DISABLED_ISSUES + ctx.attr.disabled_issues:
        params.extend(["--disable", issue])
    for issue in _DEFAULT_ENABLED_ISSUES + ctx.attr.enabled_issues:
        params.extend(["--enable", issue])
    if ctx.file.manifest:
        params.extend(["--manifest", ctx.file.manifest.short_path])
    if ctx.file.lint_config:
        params.extend(["--lint-config", ctx.file.lint_config.short_path])
    for s in ctx.files.srcs:
        params.extend(["--src", s.short_path])
    for ts in ctx.files.test_srcs:
        params.extend(["--test-src", ts.short_path])
    for rdir in res_dirs:
        params.extend(["--res-dir", rdir])
    for cp in cp_files.to_list():
        params.extend(["--cp", cp.short_path])
    for lj in lint_jars.to_list():
        params.extend(["--lint-check", lj.short_path])

    paramfile = ctx.actions.declare_file(ctx.attr.name + ".params")
    ctx.actions.write(paramfile, "\n".join(params) + "\n")

    runner = ctx.actions.declare_file(ctx.attr.name + "_runner.sh")
    runner_content = "\n".join([
        "#!/usr/bin/env bash",
        "set -euo pipefail",
        'exec "%s" \\' % ctx.executable._lint_bridge.short_path,
        '  "@%s" \\' % paramfile.short_path,
        '  --out-report "${TEST_UNDECLARED_OUTPUTS_DIR:-/tmp}/lint-report.txt"',
    ]) + "\n"
    ctx.actions.write(runner, runner_content, is_executable = True)

    direct_files = ctx.files.srcs + ctx.files.test_srcs + ctx.files.resource_files + [paramfile]
    if ctx.file.manifest:
        direct_files = direct_files + [ctx.file.manifest]
    if ctx.file.lint_config:
        direct_files = direct_files + [ctx.file.lint_config]

    runfiles = ctx.runfiles(
        files = direct_files,
        transitive_files = depset(transitive = [cp_files, lint_jars, sdk_extras.lint_platform_data]),
    ).merge(ctx.attr._lint_bridge[DefaultInfo].default_runfiles)

    return [DefaultInfo(executable = runner, runfiles = runfiles)]

android_lint_test = rule(
    implementation = _android_lint_test_impl,
    test = True,
    attrs = {
        "srcs": attr.label_list(allow_files = [".kt", ".java"]),
        "test_srcs": attr.label_list(allow_files = [".kt", ".java"]),
        "resource_files": attr.label_list(allow_files = True),
        "manifest": attr.label(allow_single_file = [".xml"]),
        "lint_config": attr.label(allow_single_file = [".xml"]),
        "disabled_issues": attr.string_list(),
        "enabled_issues": attr.string_list(),
        "deps": attr.label_list(providers = [JavaInfo]),
        "compile_sdk": attr.int(default = ANDROID_COMPILE_SDK),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "target_sdk": attr.int(default = ANDROID_TARGET_SDK),
        "library": attr.bool(default = True),
        "werror": attr.bool(default = True),
        "_kotlin_stdlib": attr.label(
            default = Label("@android_maven//:org_jetbrains_kotlin_kotlin_stdlib"),
            allow_files = True,
        ),
        "_policy_checks": attr.label(
            default = Label("//tools/lint-bridge/checks:kotlin_policy_checks"),
            providers = [JavaInfo],
        ),
        "_lint_bridge": attr.label(
            default = Label("//tools/lint-bridge/android-lint:lint_bridge"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
        "//bazel/toolchains/android_sdk:extras_toolchain_type",
    ],
)

def _ktlint_test_impl(ctx):
    files = sorted({f.short_path: f for f in ctx.files.srcs}.values(), key = lambda f: f.short_path)
    if not files:
        fail("ktlint_test %s has no Kotlin source files" % ctx.label)
    runner = ctx.actions.declare_file(ctx.attr.name + "_runner.sh")
    lines = [
        "#!/usr/bin/env bash",
        "set -euo pipefail",
        'exec "%s" --editorconfig="%s" \\' % (
            ctx.executable._ktlint.short_path,
            ctx.files._editorconfig[0].short_path,
        ),
    ]
    for f in files:
        lines.append('  "%s" \\' % f.short_path)
    lines[-1] = lines[-1].rstrip(" \\")

    ctx.actions.write(runner, "\n".join(lines) + "\n", is_executable = True)
    runfiles = ctx.runfiles(
        files = files + ctx.files._editorconfig,
    ).merge(ctx.attr._ktlint[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = runner, runfiles = runfiles)]

ktlint_test = rule(
    implementation = _ktlint_test_impl,
    test = True,
    attrs = {
        "srcs": attr.label_list(allow_files = [".kt", ".kts"], mandatory = True),
        "_editorconfig": attr.label(
            default = Label("//:.editorconfig"),
            allow_files = True,
        ),
        "_ktlint": attr.label(
            default = Label("//tools/lint-bridge:ktlint_cli"),
            executable = True,
            cfg = "exec",
        ),
    },
)
