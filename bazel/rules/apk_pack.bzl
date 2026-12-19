"""Contract-enforcing APK/AAB packers and audit test rules."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")
load(":dex_r8.bzl", "collect_runtime_jars")
load(":fgs_manifest.bzl", "FgsManifestInfo")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")
load(":staging.bzl", "expect_single_file")
load(":transitions.bzl", "android_arm64_build_transition")

ApkPackInfo = provider(
    doc = "Build-derived contract inputs exported by pack_apk for zero-hardcode APK auditing.",
    fields = {
        "native_lib_paths": "List of APK-relative lib/<abi>/<name>.so paths declared on pack_apk.",
        "stored_asset_paths": "List of APK-relative assets/<rel> paths from stored_asset_files.",
        "compressed_asset_paths": "List of APK-relative assets/<rel> paths from compressed_asset_files.",
        "stored_asset_dir_specs": "List of (apk_prefix, File) pairs for stored_asset_dirs.",
        "has_baseline_profile": "Bool indicating whether baseline_profile was provided.",
    },
)

def _pack_apk_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_apk = ctx.actions.declare_file(ctx.attr.name + ".apk")
    resource_jars = collect_runtime_jars(ctx.attr.deps)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--base-apk", ctx.file.base_apk.path)
    args.add("--min-sdk", str(ctx.attr.min_sdk))

    extra_inputs = [ctx.file.base_apk, ctx.file.keystore]
    if ctx.file.dex_zip:
        args.add("--dex-zip", ctx.file.dex_zip.path)
        extra_inputs.append(ctx.file.dex_zip)

    args.add_all(resource_jars, before_each = "--resource-jar")
    args.add_all(ctx.attr.abi_filters, before_each = "--abi-filter")

    expected_stored_assets = []
    expected_compressed_assets = []
    expected_stored_asset_dirs = []
    for target, rel_path in ctx.attr.stored_asset_files.items():
        f = expect_single_file(target, "stored_asset_files")
        args.add("--stored-asset", "%s=%s" % (rel_path, f.path))
        expected_stored_assets.append("assets/" + rel_path.lstrip("/"))
        extra_inputs.append(f)

    for target, rel_path in ctx.attr.compressed_asset_files.items():
        f = expect_single_file(target, "compressed_asset_files")
        args.add("--compressed-asset", "%s=%s" % (rel_path, f.path))
        expected_compressed_assets.append("assets/" + rel_path.lstrip("/"))
        extra_inputs.append(f)

    for target, rel_prefix in ctx.attr.stored_asset_dirs.items():
        files = target.files.to_list()
        for f in files:
            if f.is_directory:
                args.add("--stored-asset-dir", "%s=%s" % (rel_prefix, f.path))
                expected_stored_asset_dirs.append((rel_prefix, f))
            else:
                rel = "%s/%s" % (rel_prefix.rstrip("/"), f.basename) if rel_prefix else f.basename
                args.add("--stored-asset", "%s=%s" % (rel, f.path))
                expected_stored_assets.append("assets/" + rel.lstrip("/"))
            extra_inputs.append(f)

    expected_native_libs = []
    for target, rel_lib in ctx.attr.native_libs.items():
        f = expect_single_file(target, "native_libs")
        args.add("--native-lib", "%s=%s" % (rel_lib, f.path))
        expected_native_libs.append("lib/" + rel_lib.lstrip("/"))
        extra_inputs.append(f)

    if ctx.file.baseline_profile:
        args.add("--baseline-prof", ctx.file.baseline_profile.path)
        extra_inputs.append(ctx.file.baseline_profile)

    args.add("--zipalign", android_sdk.zip_align.executable.path)
    args.add("--keystore", ctx.file.keystore.path)
    args.add("--out-apk", out_apk.path)

    ctx.actions.run(
        mnemonic = "ApkPack",
        progress_message = "Packing 16 KB-aligned signed APK %{label}",
        executable = ctx.executable._apk_packer,
        tools = [android_sdk.zip_align],
        arguments = [args],
        inputs = depset(extra_inputs, transitive = [resource_jars]),
        outputs = [out_apk],
    )
    return [
        DefaultInfo(files = depset([out_apk])),
        ApkPackInfo(
            native_lib_paths = expected_native_libs,
            stored_asset_paths = expected_stored_assets,
            compressed_asset_paths = expected_compressed_assets,
            stored_asset_dir_specs = expected_stored_asset_dirs,
            has_baseline_profile = bool(ctx.file.baseline_profile),
        ),
    ]

_pack_apk_raw = rule(
    implementation = _pack_apk_impl,
    cfg = android_arm64_build_transition,
    attrs = {
        "abi_filters": attr.string_list(default = ["arm64-v8a"]),
        "base_apk": attr.label(allow_single_file = [".apk", ".ap_"], mandatory = True),
        "build_mode": attr.string(default = "debug", values = ["debug", "release"]),
        "dex_zip": attr.label(allow_single_file = [".zip"]),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "stored_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "compressed_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "stored_asset_dirs": attr.label_keyed_string_dict(allow_files = True),
        "native_libs": attr.label_keyed_string_dict(allow_files = True),
        "baseline_profile": attr.label(allow_single_file = [".txt"]),
        "keystore": attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
        "_apk_packer": attr.label(
            default = Label("//tools/apk-packer:apk_packer"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _expose_apk_impl(ctx):
    src = ctx.attr.src
    in_apk = ctx.file.src
    out_path = ctx.attr.out if ctx.attr.out else ctx.attr.name + ".apk"
    out_apk = ctx.actions.declare_file(out_path)
    ctx.actions.symlink(output = out_apk, target_file = in_apk)
    providers = [DefaultInfo(files = depset([out_apk]))]
    if ApkPackInfo in src:
        providers.append(src[ApkPackInfo])
    return providers

_expose_apk = rule(
    implementation = _expose_apk_impl,
    attrs = {
        "src": attr.label(allow_single_file = [".apk"], mandatory = True),
        "out": attr.string(default = ""),
    },
)

def pack_apk(name, out = None, visibility = None, tags = None, testonly = None, **kwargs):
    """Packs an Android ARM64 APK and exposes it in the top-level bazel-bin tree without ST-* hashes."""
    raw_name = "_" + name + "_raw"
    raw_tags = list(tags) if tags else []
    if "manual" not in raw_tags:
        raw_tags.append("manual")
    _pack_apk_raw(
        name = raw_name,
        tags = raw_tags,
        testonly = testonly,
        visibility = ["//visibility:private"],
        **kwargs,
    )
    _expose_apk(
        name = name,
        src = ":" + raw_name,
        out = out if out else name + ".apk",
        tags = tags,
        testonly = testonly,
        visibility = visibility,
    )

def _apk_audit_test_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    py3 = resolve_exec_py3(ctx)
    report = ctx.actions.declare_file(ctx.attr.name + "_report.txt")

    args = [
        ctx.file._audit_script.path,
        "apk",
        "--apk",
        ctx.file.apk.path,
        "--zipalign",
        android_sdk.zip_align.executable.path,
        "--apksigner",
        android_sdk.apk_signer.executable.path,
        "--aapt2",
        android_sdk.aapt2.executable.path,
        "--out-report",
        report.path,
    ]
    extra_inputs = _append_pack_audit_args(
        args,
        ctx.attr.apk,
        ctx.attr.required_nonempty_entries,
        ctx.attr.forbidden_asset_prefixes,
    )
    for prefix, min_count in ctx.attr.min_process_prefix_counts.items():
        args.extend(["--min-process-prefix", "%s=%s" % (prefix, min_count)])
    for target in ctx.attr.fgs_manifests:
        info = target[FgsManifestInfo]
        args.extend(["--expected-service-fgs-types", "%s=%s" % (info.service, "|".join(info.types))])

    ctx.actions.run(
        mnemonic = "ApkAudit",
        progress_message = "Auditing APK contract for %{label}",
        executable = py3.executable,
        arguments = args,
        inputs = [ctx.file.apk, ctx.file._audit_script, ctx.file._elf_audit] + extra_inputs,
        tools = [android_sdk.zip_align, android_sdk.apk_signer, android_sdk.aapt2, py3.files],
        outputs = [report],
        env = {"PYTHONPATH": "."},
    )
    return _audit_runner_providers(ctx, report)

def _append_pack_audit_args(args, target, required_nonempty_entries, forbidden_asset_prefixes):
    extra_inputs = []
    if ApkPackInfo in target:
        info = target[ApkPackInfo]
        for so in info.native_lib_paths:
            args.extend(["--expected-so", so])
        for asset in info.stored_asset_paths:
            args.extend(["--expected-stored-asset", asset])
        for asset in info.compressed_asset_paths:
            args.extend(["--expected-compressed-asset", asset])
        for prefix, dir_file in info.stored_asset_dir_specs:
            args.extend(["--expected-stored-asset-dir", "%s=%s" % (prefix, dir_file.path)])
            extra_inputs.append(dir_file)
        if info.has_baseline_profile:
            args.append("--require-baseline-profile")
    for entry in required_nonempty_entries:
        args.extend(["--required-nonempty-entry", entry])
    for prefix in forbidden_asset_prefixes:
        args.extend(["--forbidden-asset-prefix", prefix])
    return extra_inputs

def _audit_runner_providers(ctx, report):
    runner = ctx.actions.declare_file(ctx.attr.name + "_runner.sh")
    ctx.actions.write(
        runner,
        '#!/usr/bin/env bash\nset -euo pipefail\ncat "%s"\n' % report.short_path,
        is_executable = True,
    )
    return [DefaultInfo(executable = runner, runfiles = ctx.runfiles(files = [report]))]

apk_audit_test = rule(
    implementation = _apk_audit_test_impl,
    test = True,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        apk = attr.label(allow_single_file = [".apk"], mandatory = True),
        fgs_manifests = attr.label_list(providers = [FgsManifestInfo]),
        forbidden_asset_prefixes = attr.string_list(),
        required_nonempty_entries = attr.string_list(),
        min_process_prefix_counts = attr.string_dict(),
        _audit_script = attr.label(
            default = Label("//bazel/rules:apk_audit.py"),
            allow_single_file = True,
        ),
        _elf_audit = attr.label(
            default = Label("//bazel/rules:elf_audit.py"),
            allow_single_file = True,
        ),
    ),
    toolchains = [
        "@rules_android//toolchains/android_sdk:toolchain_type",
    ],
)

def _pack_aab_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_path = ctx.attr.out if ctx.attr.out else ctx.attr.name + ".aab"
    out_aab = ctx.actions.declare_file(out_path)

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--apk", ctx.file.apk.path)
    args.add("--aapt2", android_sdk.aapt2.executable.path)
    args.add("--min-sdk", str(ctx.attr.min_sdk))
    args.add("--out-aab", out_aab.path)

    inputs = [ctx.file.apk]
    if ctx.file.keystore:
        args.add("--keystore", ctx.file.keystore.path)
        inputs.append(ctx.file.keystore)

    ctx.actions.run(
        mnemonic = "AabPack",
        progress_message = "Packing Android App Bundle %{label}",
        executable = ctx.executable._aab_packer,
        tools = [android_sdk.aapt2],
        arguments = [args],
        inputs = depset(inputs),
        outputs = [out_aab],
    )

    providers = [DefaultInfo(files = depset([out_aab]))]
    if ApkPackInfo in ctx.attr.apk:
        providers.append(ctx.attr.apk[ApkPackInfo])
    return providers

pack_aab = rule(
    implementation = _pack_aab_impl,
    attrs = {
        "apk": attr.label(allow_single_file = [".apk"], mandatory = True),
        "keystore": attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "out": attr.string(default = ""),
        "_aab_packer": attr.label(
            default = Label("//tools/apk-packer:aab_packer"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _aab_audit_test_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    java_runtime = ctx.toolchains["@bazel_tools//tools/jdk:runtime_toolchain_type"].java_runtime
    jarsigner = java_runtime.java_executable_exec_path.rsplit("/", 1)[0] + "/jarsigner"
    if java_runtime.java_executable_exec_path.endswith(".exe"):
        jarsigner += ".exe"
    report = ctx.actions.declare_file(ctx.attr.name + "_report.txt")

    args = [
        ctx.file._audit_script.path,
        "aab",
        "--aab",
        ctx.file.aab.path,
        "--bundletool",
        ctx.executable._bundletool.path,
        "--out-report",
        report.path,
    ]
    if ctx.attr.require_signature:
        args.extend(["--jarsigner", jarsigner])

    extra_inputs = _append_pack_audit_args(
        args,
        ctx.attr.aab,
        ctx.attr.required_nonempty_entries,
        ctx.attr.forbidden_asset_prefixes,
    )

    ctx.actions.run(
        mnemonic = "AabAudit",
        progress_message = "Auditing AAB contract for %{label}",
        executable = py3.executable,
        arguments = args,
        inputs = depset(
            [ctx.file.aab, ctx.file._audit_script, ctx.file._elf_audit] + extra_inputs,
            transitive = [java_runtime.files],
        ),
        tools = [ctx.attr._bundletool[DefaultInfo].files_to_run, py3.files],
        outputs = [report],
        env = {"PYTHONPATH": "."},
    )
    return _audit_runner_providers(ctx, report)

aab_audit_test = rule(
    implementation = _aab_audit_test_impl,
    test = True,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        aab = attr.label(allow_single_file = [".aab"], mandatory = True),
        forbidden_asset_prefixes = attr.string_list(),
        require_signature = attr.bool(default = True),
        required_nonempty_entries = attr.string_list(),
        _audit_script = attr.label(
            default = Label("//bazel/rules:apk_audit.py"),
            allow_single_file = True,
        ),
        _elf_audit = attr.label(
            default = Label("//bazel/rules:elf_audit.py"),
            allow_single_file = True,
        ),
        _bundletool = attr.label(
            default = Label("//tools/apk-packer:bundletool_runner"),
            executable = True,
            cfg = "exec",
        ),
    ),
    toolchains = [
        "@bazel_tools//tools/jdk:runtime_toolchain_type",
    ],
)
