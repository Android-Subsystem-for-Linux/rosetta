"""Contract-enforcing APK, feature split APK, and App Bundle (.aab) packer rules."""

load("@rules_android//providers:providers.bzl", "AndroidIdeInfo", "AndroidLibraryResourceClassJarProvider", "AndroidNativeLibsInfo")
load("@rules_java//java/common:java_info.bzl", "JavaInfo")
load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK", "ANDROID_TARGET_SDK")
load(":dex_r8.bzl", "collect_runtime_jars")
load(":staging.bzl", "expect_single_file")
load(":starlark_utils.bzl", "extract_res_root")
load(":transitions.bzl", "android_arm64_build_transition", "android_arm64_platform_transition")

ApkPackInfo = provider(
    doc = "Build-derived contract inputs exported by pack_apk and pack_feature_split for zero-hardcode auditing.",
    fields = {
        "native_lib_paths": "List of APK-relative lib/<abi>/<name>.so paths declared on the packer rule.",
        "stored_asset_paths": "List of APK-relative assets/<rel> paths from stored_asset_files.",
        "compressed_asset_paths": "List of APK-relative assets/<rel> paths from compressed_asset_files.",
        "stored_asset_dir_specs": "List of (apk_prefix, File) pairs for stored_asset_dirs.",
        "compressed_asset_dir_specs": "List of (apk_prefix, File) pairs for compressed_asset_dirs.",
        "has_baseline_profile": "Bool indicating whether baseline_profile was provided.",
        "build_mode": "Build mode ('debug' or 'release').",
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
    expected_compressed_asset_dirs = []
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

    for target, rel_prefix in ctx.attr.compressed_asset_dirs.items():
        files = target.files.to_list()
        for f in files:
            if f.is_directory:
                args.add("--compressed-asset-dir", "%s=%s" % (rel_prefix, f.path))
                expected_compressed_asset_dirs.append((rel_prefix, f))
            else:
                rel = "%s/%s" % (rel_prefix.rstrip("/"), f.basename) if rel_prefix else f.basename
                args.add("--compressed-asset", "%s=%s" % (rel, f.path))
                expected_compressed_assets.append("assets/" + rel.lstrip("/"))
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
        compressed_asset_dirs = expected_compressed_asset_dirs,
        native_libs = expected_native_libs,
    )

def _resolve_base_resource_apk(ctx, rule_name):
    has_apk = ctx.file.base_apk != None
    has_bin = ctx.attr.base_binary != None
    if has_apk == has_bin:
        fail("%s %s must set exactly one of base_apk or base_binary" % (rule_name, ctx.label))
    if has_bin:
        res_apk = ctx.attr.base_binary[AndroidIdeInfo].resource_apk
        if res_apk == None:
            fail("%s %s base_binary %s has no AndroidIdeInfo.resource_apk" % (rule_name, ctx.label, ctx.attr.base_binary.label))
        return res_apk
    return ctx.file.base_apk

def _relink_release_base_apk(ctx, android_sdk, base_apk_file, resource_apk_file, merged_manifest):
    ext = ("." + base_apk_file.extension) if base_apk_file.extension else ".apk"
    out = ctx.actions.declare_file(ctx.attr.name + "_release_manifest_base" + ext)
    ctx.actions.run(
        mnemonic = "RelinkReleaseManifest",
        progress_message = "Relinking non-debuggable release manifest for %{label}",
        executable = ctx.executable._relink_release_manifest,
        tools = [android_sdk.aapt2],
        arguments = [
            "--aapt2",
            android_sdk.aapt2.executable.path,
            "--android-jar",
            android_sdk.android_jar.path,
            "--resource-apk",
            resource_apk_file.path,
            "--base-apk",
            base_apk_file.path,
            "--manifest",
            merged_manifest.path,
            "--out-apk",
            out.path,
        ],
        inputs = [android_sdk.android_jar, resource_apk_file, base_apk_file, merged_manifest],
        outputs = [out],
    )
    return out

def _pack_apk_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_apk = ctx.actions.declare_file(ctx.attr.name + ".apk")
    resource_jars = collect_runtime_jars(ctx.attr.deps)
    has_apk = ctx.file.base_apk != None
    has_bin = ctx.attr.base_binary != None
    if has_apk == has_bin:
        fail("pack_apk %s must set exactly one of base_apk or base_binary" % ctx.label)

    using_resource_apk = False
    if has_bin:
        ide_info = ctx.attr.base_binary[AndroidIdeInfo]
        res_apk = ide_info.resource_apk
        if res_apk == None:
            fail("pack_apk %s base_binary %s has no AndroidIdeInfo.resource_apk" % (ctx.label, ctx.attr.base_binary.label))
        if ctx.file.dex_zip:
            base_apk_file = res_apk
            using_resource_apk = True
        else:
            if ide_info.signed_apk == None:
                fail("pack_apk %s base_binary %s without dex_zip has no AndroidIdeInfo.signed_apk" % (ctx.label, ctx.attr.base_binary.label))
            base_apk_file = ide_info.signed_apk
        if ctx.attr.build_mode == "release":
            merged_manifest = ide_info.generated_manifest
            if merged_manifest == None:
                fail("pack_apk %s release build requires AndroidIdeInfo.generated_manifest on %s" % (ctx.label, ctx.attr.base_binary.label))
            base_apk_file = _relink_release_base_apk(
                ctx,
                android_sdk,
                base_apk_file,
                res_apk,
                merged_manifest,
            )
    else:
        if ctx.attr.build_mode == "release":
            fail("pack_apk %s with build_mode = 'release' requires base_binary so AndroidManifest.xml can be relinked without --debug-mode" % ctx.label)
        base_apk_file = ctx.file.base_apk

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--base-apk", base_apk_file.path)
    args.add("--min-sdk", str(ctx.attr.min_sdk))

    extra_inputs = [base_apk_file, ctx.file.keystore]
    if ctx.file.dex_zip:
        args.add("--dex-zip", ctx.file.dex_zip.path)
        extra_inputs.append(ctx.file.dex_zip)

    transitive_inputs = [resource_jars]
    if using_resource_apk:
        aar_native_zips = _collect_aar_native_lib_zips(ctx.attr.deps)
        args.add_all(aar_native_zips, before_each = "--aar-native-libs-zip")
        transitive_inputs.append(aar_native_zips)
        if ctx.file.deploy_jar:
            args.add("--java-resources-jar", ctx.file.deploy_jar.path)
            extra_inputs.append(ctx.file.deploy_jar)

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
        inputs = depset(extra_inputs, transitive = transitive_inputs),
        outputs = [out_apk],
    )
    return [
        DefaultInfo(files = depset([out_apk])),
        ApkPackInfo(
            native_lib_paths = packed.native_libs,
            stored_asset_paths = packed.stored_assets,
            compressed_asset_paths = packed.compressed_assets,
            stored_asset_dir_specs = packed.stored_asset_dirs,
            compressed_asset_dir_specs = packed.compressed_asset_dirs,
            has_baseline_profile = bool(ctx.file.baseline_profile),
            build_mode = ctx.attr.build_mode,
            split_name = "",
            base_apk = None,
        ),
    ]

_pack_apk_raw = rule(
    implementation = _pack_apk_impl,
    cfg = android_arm64_platform_transition,
    attrs = {
        "abi_filters": attr.string_list(default = ["arm64-v8a"]),
        "base_apk": attr.label(allow_single_file = [".apk", ".ap_"]),
        "base_binary": attr.label(providers = [AndroidIdeInfo]),
        "build_mode": attr.string(default = "debug", values = ["debug", "release"]),
        "deploy_jar": attr.label(allow_single_file = [".jar"]),
        "dex_zip": attr.label(allow_single_file = [".zip"]),
        "deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "stored_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "compressed_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "stored_asset_dirs": attr.label_keyed_string_dict(allow_files = True),
        "compressed_asset_dirs": attr.label_keyed_string_dict(allow_files = True),
        "native_libs": attr.label_keyed_string_dict(allow_files = True, cfg = android_arm64_build_transition),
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
            default = Label("//tools/apk-packer/apk:apk_packer"),
            executable = True,
            cfg = "exec",
        ),
        "_relink_release_manifest": attr.label(
            default = Label("//bazel/rules:relink_release_manifest_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _pack_feature_split_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_apk = ctx.actions.declare_file(ctx.attr.name + ".apk")
    base_apk_file = _resolve_base_resource_apk(ctx, "pack_feature_split")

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

    base_aar_native_zips = _collect_aar_native_lib_zips(ctx.attr.base_deps).to_list()
    base_aar_native_paths = {
        f.path: True
        for f in base_aar_native_zips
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
    args.add("--base-apk", base_apk_file.path)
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

    extra_inputs = [base_apk_file, android_sdk.android_jar, ctx.file.keystore]
    if ctx.attr.base_binary != None:
        args.add_all(base_aar_native_zips, before_each = "--base-aar-native-libs-zip")
        extra_inputs.extend(base_aar_native_zips)

    if ctx.file.dex_zip:
        args.add("--dex-zip", ctx.file.dex_zip.path)
        extra_inputs.append(ctx.file.dex_zip)
    if ctx.file.linked_resources_apk:
        args.add("--linked-resources-apk", ctx.file.linked_resources_apk.path)
        extra_inputs.append(ctx.file.linked_resources_apk)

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
    args.add_all(ctx.attr.excluded_native_libs, before_each = "--excluded-native-lib")
    args.add_all(feature_aar_native_zips, before_each = "--aar-native-libs-zip")

    if ctx.files.resource_files and not ctx.file.linked_resources_apk:
        if not ctx.attr.resource_package:
            fail("pack_feature_split %s with resource_files must set resource_package" % ctx.label)
        args.add("--resource-package", ctx.attr.resource_package)
        args.add("--resource-package-id", ctx.attr.resource_package_id)
        _append_resource_file_args(ctx, args, extra_inputs, "pack_feature_split")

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
            compressed_asset_dir_specs = packed.compressed_asset_dirs,
            has_baseline_profile = False,
            build_mode = ctx.attr.build_mode,
            split_name = ctx.attr.split_name,
            base_apk = ctx.file.base_apk,
        ),
    ]

_pack_feature_split_raw = rule(
    implementation = _pack_feature_split_impl,
    cfg = android_arm64_platform_transition,
    attrs = {
        "abi_filters": attr.string_list(default = ["arm64-v8a"]),
        "base_apk": attr.label(allow_single_file = [".apk", ".ap_"]),
        "base_binary": attr.label(providers = [AndroidIdeInfo]),
        "base_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "build_mode": attr.string(default = "debug", values = ["debug", "release"]),
        "compressed_asset_dirs": attr.label_keyed_string_dict(allow_files = True),
        "compressed_asset_files": attr.label_keyed_string_dict(allow_files = True),
        "dex_zip": attr.label(allow_single_file = [".zip"]),
        "excluded_native_libs": attr.string_list(),
        "feature_deps": attr.label_list(providers = [JavaInfo], mandatory = True),
        "keystore": attr.label(
            default = Label("@rules_android//tools/android:debug_keystore"),
            allow_single_file = True,
        ),
        "keystore_alias": attr.string(default = "androiddebugkey"),
        "keystore_pass": attr.string(default = "android"),
        "linked_resources_apk": attr.label(allow_single_file = [".apk"]),
        "manifest_components_file": attr.label(allow_single_file = [".xml"]),
        "manifest_components_xml": attr.string(default = ""),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "native_lib_files": attr.label_list(allow_files = [".so"], cfg = android_arm64_build_transition),
        "native_libs": attr.label_keyed_string_dict(allow_files = True, cfg = android_arm64_build_transition),
        "resource_files": attr.label_list(allow_files = True),
        "resource_package": attr.string(default = ""),
        "resource_package_id": attr.string(default = "0x80"),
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
            default = Label("//tools/apk-packer/feature-split:feature_split_packer"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _link_feature_resources_impl(ctx):
    android_sdk = ctx.toolchains["@rules_android//toolchains/android_sdk:toolchain_type"].android_sdk_info
    out_linked_apk = ctx.actions.declare_file(ctx.attr.name + "_linked.apk")
    out_r_jar = ctx.actions.declare_file(ctx.attr.name + "_r.jar")
    base_apk_file = _resolve_base_resource_apk(ctx, "link_feature_resources")

    args = ctx.actions.args()
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")
    args.add("--split-name", ctx.attr.split_name)
    args.add("--base-apk", base_apk_file.path)
    args.add("--android-jar", android_sdk.android_jar.path)
    args.add("--aapt2", android_sdk.aapt2.executable.path)
    args.add("--min-sdk", str(ctx.attr.min_sdk))
    args.add("--target-sdk", str(ctx.attr.target_sdk))
    args.add("--title-resource", ctx.attr.title_resource)
    args.add("--resource-package", ctx.attr.resource_package)
    args.add("--resource-package-id", ctx.attr.resource_package_id)

    extra_inputs = [base_apk_file, android_sdk.android_jar]
    if ctx.file.manifest_components_file and ctx.attr.manifest_components_xml:
        fail("link_feature_resources %s cannot set both manifest_components_file and manifest_components_xml" % ctx.label)
    if ctx.file.manifest_components_file:
        args.add("--manifest-components-file", ctx.file.manifest_components_file.path)
        extra_inputs.append(ctx.file.manifest_components_file)
    elif ctx.attr.manifest_components_xml:
        components_file = ctx.actions.declare_file(ctx.attr.name + "_manifest_components.xml")
        ctx.actions.write(output = components_file, content = ctx.attr.manifest_components_xml)
        args.add("--manifest-components-file", components_file.path)
        extra_inputs.append(components_file)

    _append_resource_file_args(ctx, args, extra_inputs, "link_feature_resources")

    args.add("--out-linked-apk", out_linked_apk.path)
    args.add("--out-r-jar", out_r_jar.path)

    ctx.actions.run(
        mnemonic = "FeatureSplitLinkResources",
        progress_message = "Linking feature split '%s' resources for %%{label}" % ctx.attr.split_name,
        executable = ctx.executable._feature_split_resources,
        tools = [android_sdk.aapt2],
        arguments = [args],
        inputs = depset(extra_inputs),
        outputs = [out_linked_apk, out_r_jar],
    )
    return [
        DefaultInfo(files = depset([out_linked_apk, out_r_jar])),
        OutputGroupInfo(
            linked_apk = depset([out_linked_apk]),
            r_jar = depset([out_r_jar]),
        ),
    ]

_link_feature_resources_rule = rule(
    implementation = _link_feature_resources_impl,
    attrs = {
        "base_apk": attr.label(allow_single_file = [".apk", ".ap_"]),
        "base_binary": attr.label(providers = [AndroidIdeInfo]),
        "manifest_components_file": attr.label(allow_single_file = [".xml"]),
        "manifest_components_xml": attr.string(default = ""),
        "min_sdk": attr.int(default = ANDROID_MIN_SDK),
        "resource_files": attr.label_list(allow_files = True, mandatory = True),
        "resource_package": attr.string(mandatory = True),
        "resource_package_id": attr.string(default = "0x80"),
        "split_name": attr.string(mandatory = True),
        "target_sdk": attr.int(default = ANDROID_TARGET_SDK),
        "title_resource": attr.string(mandatory = True),
        "_feature_split_resources": attr.label(
            default = Label("//tools/apk-packer/feature-split:feature_split_resources"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)

def _append_resource_file_args(ctx, args, extra_inputs, rule_name):
    for rf in ctx.files.resource_files:
        rroot = extract_res_root(rf.path)
        if rroot == None:
            fail("%s %s resource_file %s is not under a res/ directory" % (rule_name, ctx.label, rf.path))
        rel = rf.path[len(rroot) + 1:]
        args.add("--resource-file", "%s=%s" % (rel, rf.path))
        extra_inputs.append(rf)

def link_feature_resources(name, manifest_components = None, **kwargs):
    """Links a feature split's resources once into `linked_apk` and `r_jar` output groups."""
    raw_kwargs = dict(kwargs)
    if manifest_components != None:
        if type(manifest_components) == "string" and "<" in manifest_components:
            raw_kwargs["manifest_components_xml"] = manifest_components
        else:
            raw_kwargs["manifest_components_file"] = manifest_components
    _link_feature_resources_rule(name = name, **raw_kwargs)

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
    _expose_apk(
        name = name,
        src = ":" + raw_name,
        out = out if out else name + ".apk",
        tags = tags,
        testonly = testonly,
        visibility = visibility,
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
            default = Label("//tools/apk-packer/aab:aab_packer"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_android//toolchains/android_sdk:toolchain_type"],
)
