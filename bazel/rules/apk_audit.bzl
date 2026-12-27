"""Contract-enforcing APK, Feature Split APK, and AAB audit test rules."""

load(":apk_pack.bzl", "AabPackInfo", "ApkPackInfo")
load(":fgs_manifest.bzl", "FgsManifestInfo")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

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
        for prefix, dir_file in info.compressed_asset_dir_specs:
            args.extend(["--expected-compressed-asset-dir", "%s=%s" % (prefix, dir_file.path)])
            extra_inputs.append(dir_file)
        if info.has_baseline_profile:
            args.append("--require-baseline-profile")
    for entry in required_nonempty_entries:
        args.extend(["--required-nonempty-entry", entry])
    for prefix in forbidden_asset_prefixes:
        args.extend(["--forbidden-asset-prefix", prefix])
    return extra_inputs

def _append_aab_audit_args(args, target, required_nonempty_entries, forbidden_asset_prefixes):
    if AabPackInfo not in target:
        return _append_pack_audit_args(
            args,
            target,
            required_nonempty_entries,
            forbidden_asset_prefixes,
        )
    extra_inputs = []
    aab_info = target[AabPackInfo]
    for mod_name, mod_info in aab_info.modules:
        args.extend(["--expected-module", mod_name])
        if mod_info == None:
            continue
        for so in mod_info.native_lib_paths:
            args.extend(["--module-expected-so", "%s:%s" % (mod_name, so)])
        for asset in mod_info.stored_asset_paths:
            args.extend(["--module-expected-stored-asset", "%s:%s" % (mod_name, asset)])
        for asset in mod_info.compressed_asset_paths:
            args.extend(["--module-expected-compressed-asset", "%s:%s" % (mod_name, asset)])
        for prefix, dir_file in mod_info.stored_asset_dir_specs:
            args.extend(["--module-expected-stored-asset-dir", "%s:%s=%s" % (mod_name, prefix, dir_file.path)])
            extra_inputs.append(dir_file)
        for prefix, dir_file in mod_info.compressed_asset_dir_specs:
            args.extend(["--module-expected-compressed-asset-dir", "%s:%s=%s" % (mod_name, prefix, dir_file.path)])
            extra_inputs.append(dir_file)
        if mod_info.has_baseline_profile:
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

def _append_erofs_audit_args(args, ctx):
    if ctx.attr.erofs_lib_prefix:
        args.extend([
            "--erofs-lib-prefix",
            ctx.attr.erofs_lib_prefix,
            "--erofs-note-name",
            ctx.attr.erofs_note_name,
            "--erofs-note-type",
            ctx.attr.erofs_note_type,
            "--erofs-note-version",
            str(ctx.attr.erofs_note_version),
        ])

def _apk_audit_test_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    py3 = resolve_exec_py3(ctx)
    report = ctx.actions.declare_file(ctx.attr.name + "_report.txt")

    args = [
        ctx.file._audit_script.path,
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
    _append_erofs_audit_args(args, ctx)
    extra_inputs = _append_pack_audit_args(
        args,
        ctx.attr.apk,
        ctx.attr.required_nonempty_entries,
        ctx.attr.forbidden_asset_prefixes,
    )
    expected_split = ctx.attr.expected_split_name
    base_apk_file = ctx.file.base_apk
    if ApkPackInfo in ctx.attr.apk:
        info = ctx.attr.apk[ApkPackInfo]
        if not expected_split and info.split_name:
            expected_split = info.split_name
        if not base_apk_file and info.base_apk:
            base_apk_file = info.base_apk
    if expected_split or ctx.attr.require_feature_split:
        args.append("--require-feature-split")
    if expected_split:
        args.extend(["--expected-split-name", expected_split])
    if base_apk_file:
        args.extend(["--base-apk-no-class-overlap", base_apk_file.path])
        extra_inputs.append(base_apk_file)

    for prefix, min_count in ctx.attr.min_process_prefix_counts.items():
        args.extend(["--min-process-prefix", "%s=%s" % (prefix, min_count)])
    for entry in ctx.attr.forbidden_entries:
        args.extend(["--forbidden-entry", entry])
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

apk_audit_test = rule(
    implementation = _apk_audit_test_impl,
    test = True,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        apk = attr.label(allow_single_file = [".apk"], mandatory = True),
        base_apk = attr.label(allow_single_file = [".apk"]),
        expected_split_name = attr.string(default = ""),
        fgs_manifests = attr.label_list(providers = [FgsManifestInfo]),
        forbidden_asset_prefixes = attr.string_list(),
        forbidden_entries = attr.string_list(),
        min_process_prefix_counts = attr.string_dict(),
        require_feature_split = attr.bool(default = False),
        required_nonempty_entries = attr.string_list(),
        erofs_lib_prefix = attr.string(default = "libasl.erofs."),
        erofs_note_name = attr.string(default = "ASL_EROFS"),
        erofs_note_type = attr.string(default = "0x41534c01"),
        erofs_note_version = attr.int(default = 1),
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

def _aab_audit_test_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    py3 = resolve_exec_py3(ctx)
    java_runtime = ctx.toolchains["@bazel_tools//tools/jdk:runtime_toolchain_type"].java_runtime
    jarsigner = java_runtime.java_executable_exec_path.rsplit("/", 1)[0] + "/jarsigner"
    if java_runtime.java_executable_exec_path.endswith(".exe"):
        jarsigner += ".exe"
    report = ctx.actions.declare_file(ctx.attr.name + "_report.txt")

    args = [
        ctx.file._aab_audit_script.path,
        "--aab",
        ctx.file.aab.path,
        "--bundletool",
        ctx.executable._bundletool.path,
        "--out-report",
        report.path,
    ]
    _append_erofs_audit_args(args, ctx)
    if ctx.attr.require_signature:
        args.extend(["--jarsigner", jarsigner])
    if ctx.attr.verify_build_apks:
        args.extend([
            "--verify-build-apks",
            "--aapt2",
            android_sdk.aapt2.executable.path,
            "--zipalign",
            android_sdk.zip_align.executable.path,
            "--keystore",
            ctx.file._keystore.path,
        ])

    extra_inputs = _append_aab_audit_args(
        args,
        ctx.attr.aab,
        ctx.attr.required_nonempty_entries,
        ctx.attr.forbidden_asset_prefixes,
    )
    if ctx.attr.verify_build_apks:
        extra_inputs.append(ctx.file._keystore)

    ctx.actions.run(
        mnemonic = "AabAudit",
        progress_message = "Auditing AAB contract for %{label}",
        executable = py3.executable,
        arguments = args,
        inputs = depset(
            [
                ctx.file.aab,
                ctx.file._aab_audit_script,
                ctx.file._apk_audit_script,
                ctx.file._elf_audit,
            ] + extra_inputs,
            transitive = [java_runtime.files],
        ),
        tools = [
            android_sdk.aapt2,
            android_sdk.zip_align,
            ctx.attr._bundletool[DefaultInfo].files_to_run,
            py3.files,
        ],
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
        verify_build_apks = attr.bool(default = True),
        erofs_lib_prefix = attr.string(default = "libasl.erofs."),
        erofs_note_name = attr.string(default = "ASL_EROFS"),
        erofs_note_type = attr.string(default = "0x41534c01"),
        erofs_note_version = attr.int(default = 1),
        _aab_audit_script = attr.label(
            default = Label("//bazel/rules:aab_audit.py"),
            allow_single_file = True,
        ),
        _apk_audit_script = attr.label(
            default = Label("//bazel/rules:apk_audit.py"),
            allow_single_file = True,
        ),
        _bundletool = attr.label(
            default = Label("//tools/apk-packer:bundletool_runner"),
            executable = True,
            cfg = "exec",
        ),
        _elf_audit = attr.label(
            default = Label("//bazel/rules:elf_audit.py"),
            allow_single_file = True,
        ),
        _keystore = attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
    ),
    toolchains = [
        "@bazel_tools//tools/jdk:runtime_toolchain_type",
        "@rules_android//toolchains/android_sdk:toolchain_type",
    ],
)
