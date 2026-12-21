"""Contract-enforcing APK/AAB/feature-split packers and audit test rules."""

load("@rules_android//providers:providers.bzl", "AndroidLibraryResourceClassJarProvider", "AndroidNativeLibsInfo")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK", "ANDROID_TARGET_SDK")
load(":dex_r8.bzl", "collect_runtime_jars")
load(":fgs_manifest.bzl", "FgsManifestInfo")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")
load(":staging.bzl", "expect_single_file")
load(":transitions.bzl", "android_arm64_build_transition")

ApkPackInfo = provider(
    doc = "Build-derived contract inputs exported by pack_apk and pack_feature_split for zero-hardcode auditing.",
    fields = {
        "native_lib_paths": "List of APK-relative lib/<abi>/<name>.so paths declared on the packer rule.",
        "stored_asset_paths": "List of APK-relative assets/<rel> paths from stored_asset_files.",
        "compressed_asset_paths": "List of APK-relative assets/<rel> paths from compressed_asset_files.",
        "stored_asset_dir_specs": "List of (apk_prefix, File) pairs for stored_asset_dirs.",
        "has_baseline_profile": "Bool indicating whether baseline_profile was provided.",
        "split_name": "Dynamic feature split name (empty string for base APK).",
        "base_apk": "Base APK File for feature splits (None for base APK).",
    },
)

AabPackInfo = provider(
    doc = "Per-module build-derived contract inputs exported by pack_aab for multi-module AAB auditing.",
    fields = {
        "modules": "List of (module_name, ApkPackInfo) tuples starting with ('base', base_info).",
        "min_sdk": "Target minSdkVersion of the App Bundle.",
    },
)

def _collect_resource_class_jars(deps):
    return depset(
        transitive = [
            d[AndroidLibraryResourceClassJarProvider].jars
            for d in deps
            if AndroidLibraryResourceClassJarProvider in d
        ],
    )

def _collect_aar_native_lib_zips(deps):
    return depset(
        transitive = [
            d[AndroidNativeLibsInfo].native_libs
            for d in deps
            if AndroidNativeLibsInfo in d
        ],
    )

def _append_asset_and_lib_args(ctx, args, extra_inputs):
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

    return struct(
        stored_assets = expected_stored_assets,
        compressed_assets = expected_compressed_assets,
        stored_asset_dirs = expected_stored_asset_dirs,
        native_libs = expected_native_libs,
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

    packed = _append_asset_and_lib_args(ctx, args, extra_inputs)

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
            native_lib_paths = packed.native_libs,
            stored_asset_paths = packed.stored_assets,
            compressed_asset_paths = packed.compressed_assets,
            stored_asset_dir_specs = packed.stored_asset_dirs,
            has_baseline_profile = bool(ctx.file.baseline_profile),
            split_name = "",
            base_apk = None,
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

def _pack_feature_split_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_apk = ctx.actions.declare_file(ctx.attr.name + ".apk")

    base_jar_list = collect_runtime_jars(ctx.attr.base_deps).to_list()
    base_jar_paths = {f.path: True for f in base_jar_list}
    feature_r_jar_paths = {
        f.path: True
        for f in _collect_resource_class_jars(ctx.attr.feature_deps).to_list()
    }
    feature_jar_list = [
        f
        for f in collect_runtime_jars(ctx.attr.feature_deps).to_list()
        if f.path not in base_jar_paths and f.path not in feature_r_jar_paths
    ]

    base_aar_native_paths = {
        f.path: True
        for f in _collect_aar_native_lib_zips(ctx.attr.base_deps).to_list()
    }
    feature_aar_native_zips = [
        f
        for f in _collect_aar_native_lib_zips(ctx.attr.feature_deps).to_list()
        if f.path not in base_aar_native_paths
    ]

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--split-name", ctx.attr.split_name)
    args.add("--base-apk", ctx.file.base_apk.path)
    args.add("--android-jar", android_sdk.android_jar.path)
    args.add("--aapt2", android_sdk.aapt2.executable.path)
    args.add("--zipalign", android_sdk.zip_align.executable.path)
    args.add("--keystore", ctx.file.keystore.path)
    args.add("--key-alias", ctx.attr.keystore_alias)
    args.add("--key-pass", ctx.attr.keystore_pass)
    args.add("--store-pass", ctx.attr.store_pass if ctx.attr.store_pass else ctx.attr.keystore_pass)
    args.add("--min-sdk", str(ctx.attr.min_sdk))
    args.add("--target-sdk", str(ctx.attr.target_sdk))
    args.add("--title-resource", ctx.attr.title_resource)
    args.add("--spi-asset-prefix", ctx.attr.spi_asset_prefix)
    if ctx.attr.build_mode == "release":
        args.add("--release")

    extra_inputs = [ctx.file.base_apk, android_sdk.android_jar, ctx.file.keystore]

    if ctx.file.manifest_components_file and ctx.attr.manifest_components_xml:
        fail("pack_feature_split %s cannot set both manifest_components_file and manifest_components_xml" % ctx.label)
    if ctx.file.manifest_components_file:
        args.add("--manifest-components-file", ctx.file.manifest_components_file.path)
        extra_inputs.append(ctx.file.manifest_components_file)
    elif ctx.attr.manifest_components_xml:
        components_file = ctx.actions.declare_file(ctx.attr.name + "_manifest_components.xml")
        ctx.actions.write(output = components_file, content = ctx.attr.manifest_components_xml)
        args.add("--manifest-components-file", components_file.path)
        extra_inputs.append(components_file)

    args.add_all(base_jar_list, before_each = "--base-jar")
    args.add_all(feature_jar_list, before_each = "--feature-jar")
    args.add_all(ctx.attr.abi_filters, before_each = "--abi-filter")
    args.add_all(feature_aar_native_zips, before_each = "--aar-native-libs-zip")

    packed = _append_asset_and_lib_args(ctx, args, extra_inputs)
    expected_native_libs = list(packed.native_libs)
    default_abi = ctx.attr.abi_filters[0] if ctx.attr.abi_filters else "arm64-v8a"
    for f in ctx.files.native_lib_files:
        rel_lib = "%s/%s" % (default_abi, f.basename)
        args.add("--native-lib", "%s=%s" % (rel_lib, f.path))
        expected_native_libs.append("lib/" + rel_lib)
        extra_inputs.append(f)

    args.add("--out-apk", out_apk.path)

    ctx.actions.run(
        mnemonic = "FeatureSplitPack",
        progress_message = "Packing 16 KB-aligned signed feature split '%s' for %%{label}" % ctx.attr.split_name,
        executable = ctx.executable._feature_split_packer,
        tools = [android_sdk.aapt2, android_sdk.zip_align],
        arguments = [args],
        inputs = depset(extra_inputs + base_jar_list + feature_jar_list + feature_aar_native_zips),
        outputs = [out_apk],
    )
    return [
        DefaultInfo(files = depset([out_apk])),
        ApkPackInfo(
            native_lib_paths = expected_native_libs,
            stored_asset_paths = packed.stored_assets,
            compressed_asset_paths = packed.compressed_assets,
            stored_asset_dir_specs = packed.stored_asset_dirs,
            has_baseline_profile = False,
            split_name = ctx.attr.split_name,
            base_apk = ctx.file.base_apk,
        ),
    ]

_pack_feature_split_raw = rule(
    implementation = _pack_feature_split_impl,
    cfg = android_arm64_build_transition,
    attrs = {
        "abi_filters": attr.string_list(default = ["arm64-v8a"]),
        "base_apk": attr.label(allow_single_file = [".apk"], mandatory = True),
        "base_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "build_mode": attr.string(default = "debug", values = ["debug", "release"]),
        "compressed_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "feature_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "keystore": attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
        "keystore_alias": attr.string(default = "androiddebugkey"),
        "keystore_pass": attr.string(default = "android"),
        "manifest_components_file": attr.label(allow_single_file = [".xml"]),
        "manifest_components_xml": attr.string(default = ""),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "native_lib_files": attr.label_list(allow_files = [".so"]),
        "native_libs": attr.label_keyed_string_dict(allow_files = True),
        "spi_asset_prefix": attr.string(default = "services"),
        "split_name": attr.string(mandatory = True),
        "store_pass": attr.string(default = ""),
        "stored_asset_dirs": attr.label_keyed_string_dict(allow_files = True),
        "stored_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "target_sdk": attr.int(default = ANDROID_TARGET_SDK),
        "title_resource": attr.string(mandatory = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
        "_feature_split_packer": attr.label(
            default = Label("//tools/apk-packer:feature_split_packer"),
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

def pack_feature_split(
        name,
        release = False,
        build_mode = None,
        manifest_components = None,
        native_libs = None,
        out = None,
        output_path = None,
        visibility = None,
        tags = None,
        testonly = None,
        **kwargs):
    """Packs a signed, 16 KB-aligned dynamic feature split APK and exposes it without ST-* hashes."""
    resolved_mode = build_mode if build_mode != None else ("release" if release else "debug")
    raw_kwargs = dict(kwargs)
    raw_kwargs["build_mode"] = resolved_mode
    if manifest_components != None:
        if type(manifest_components) == "string" and "<" in manifest_components:
            raw_kwargs["manifest_components_xml"] = manifest_components
        else:
            raw_kwargs["manifest_components_file"] = manifest_components
    if native_libs != None:
        if type(native_libs) == "dict":
            raw_kwargs["native_libs"] = native_libs
        else:
            raw_kwargs["native_lib_files"] = native_libs

    raw_name = "_" + name + "_raw"
    raw_tags = list(tags) if tags else []
    if "manual" not in raw_tags:
        raw_tags.append("manual")
    _pack_feature_split_raw(
        name = raw_name,
        tags = raw_tags,
        testonly = testonly,
        visibility = ["//visibility:private"],
        **raw_kwargs,
    )
    resolved_out = output_path if output_path else (out if out else name + ".apk")
    _expose_apk(
        name = name,
        src = ":" + raw_name,
        out = resolved_out,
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
        min_process_prefix_counts = attr.string_dict(),
        require_feature_split = attr.bool(default = False),
        required_nonempty_entries = attr.string_list(),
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
    base_info = ctx.attr.apk[ApkPackInfo] if ApkPackInfo in ctx.attr.apk else None
    modules = [("base", base_info)]
    seen_splits = {}
    for feature in ctx.attr.feature_apks:
        info = feature[ApkPackInfo]
        split_name = info.split_name
        if not split_name or split_name == "base":
            fail("pack_aab %s feature_apks entry %s has invalid split_name %r" % (ctx.label, feature.label, split_name))
        if split_name in seen_splits:
            fail("pack_aab %s has duplicate feature split_name %r" % (ctx.label, split_name))
        seen_splits[split_name] = True
        feature_file = expect_single_file(feature, "feature_apks")
        args.add("--feature-apk", "%s=%s" % (split_name, feature_file.path))
        inputs.append(feature_file)
        modules.append((split_name, info))

    if ctx.file.keystore:
        args.add("--keystore", ctx.file.keystore.path)
        args.add("--key-alias", ctx.attr.keystore_alias)
        args.add("--key-pass", ctx.attr.keystore_pass)
        args.add("--store-pass", ctx.attr.store_pass if ctx.attr.store_pass else ctx.attr.keystore_pass)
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

    providers = [
        DefaultInfo(files = depset([out_aab])),
        AabPackInfo(modules = modules, min_sdk = ctx.attr.min_sdk),
    ]
    if base_info != None:
        providers.append(base_info)
    return providers

pack_aab = rule(
    implementation = _pack_aab_impl,
    attrs = {
        "apk": attr.label(allow_single_file = [".apk"], mandatory = True),
        "feature_apks": attr.label_list(providers = [ApkPackInfo]),
        "keystore": attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
        "keystore_alias": attr.string(default = "androiddebugkey"),
        "keystore_pass": attr.string(default = "android"),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "out": attr.string(default = ""),
        "store_pass": attr.string(default = ""),
        "_aab_packer": attr.label(
            default = Label("//tools/apk-packer:aab_packer"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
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
            [ctx.file.aab, ctx.file._audit_script, ctx.file._elf_audit] + extra_inputs,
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
        _audit_script = attr.label(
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
