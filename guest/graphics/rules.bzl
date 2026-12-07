"""Starlark rule packing the guest graphics runtime bundle and Android assets tree."""

def _graphics_assets_bundle_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    spec_file = ctx.actions.declare_file(ctx.label.name + ".spec.json")

    static_map = {}
    prefix = ctx.label.package + "/assets/"
    for f in ctx.files.static_assets:
        p = f.short_path
        if not p.startswith(prefix):
            fail("static asset {} does not start with {}".format(p, prefix))
        static_map[p[len(prefix):]] = f.path

    private_map = {}
    for target, dst_name in ctx.attr.private_libs.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        private_map[dst_name] = files[0].path

    zink_map = {}
    for target, dst_name in ctx.attr.zink_libs.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        zink_map[dst_name] = files[0].path

    dri_map = {}
    for target, dst_name in ctx.attr.dri_libs.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        dri_map[dst_name] = files[0].path

    bin_map = {}
    for target, dst_name in ctx.attr.bin_exes.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        bin_map[dst_name] = files[0].path

    license_map = {}
    for target, dst_name in ctx.attr.licenses.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        license_map[dst_name] = files[0].path

    font_map = {}
    for f in ctx.files.fonts:
        font_map[f.basename] = f.path

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "strip": ndk.llvm_strip.path,
            "readelf": ndk.llvm_readelf.path,
            "sysroot_dir": ctx.file._sysroot_marker.dirname,
            "mobileglues": ctx.file.mobileglues.path,
            "private_libs": private_map,
            "zink_libs": zink_map,
            "dri_libs": dri_map,
            "bin_exes": bin_map,
            "config_json": ctx.file.config_json.path,
            "licenses": license_map,
            "fonts": font_map,
            "font_license": ctx.file.font_license.path if ctx.file.font_license else "",
            "static_assets": static_map,
        }),
    )

    args = ctx.actions.args()
    args.add(ctx.file._packer)
    args.add(spec_file)
    args.add_all([out_dir], expand_directories = False)

    inputs = [
        ctx.file._packer,
        spec_file,
        ndk.llvm_strip,
        ndk.llvm_readelf,
        ctx.file._sysroot_marker,
        ctx.file.mobileglues,
        ctx.file.config_json,
    ] + ctx.files._sysroot + ctx.files.static_assets + ctx.files.fonts
    if ctx.file.font_license:
        inputs.append(ctx.file.font_license)
    for t in ctx.attr.private_libs:
        inputs.extend(t.files.to_list())
    for t in ctx.attr.zink_libs:
        inputs.extend(t.files.to_list())
    for t in ctx.attr.dri_libs:
        inputs.extend(t.files.to_list())
    for t in ctx.attr.bin_exes:
        inputs.extend(t.files.to_list())
    for t in ctx.attr.licenses:
        inputs.extend(t.files.to_list())

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(direct = inputs, transitive = [ndk.llvm_tool_files]),
        outputs = [out_dir],
        mnemonic = "PackGraphicsAssets",
        progress_message = "Packing and auditing guest graphics runtime assets",
    )
    return [DefaultInfo(files = depset([out_dir]))]

graphics_assets_bundle = rule(
    implementation = _graphics_assets_bundle_impl,
    attrs = {
        "mobileglues": attr.label(mandatory = True, allow_single_file = True),
        "private_libs": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "zink_libs": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "dri_libs": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "bin_exes": attr.label_keyed_string_dict(default = {}, allow_files = True),
        "config_json": attr.label(mandatory = True, allow_single_file = True),
        "licenses": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "fonts": attr.label_list(default = [], allow_files = True),
        "font_license": attr.label(allow_single_file = True),
        "static_assets": attr.label_list(mandatory = True, allow_files = True),
        "_packer": attr.label(default = Label("//guest/graphics:pack_bundle.py"), allow_single_file = True),
        "_sysroot": attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot")),
        "_sysroot_marker": attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot_marker"), allow_single_file = True),
    },
    toolchains = [
        "@rules_python//python:toolchain_type",
        "//bazel/toolchains/ndk:tools_toolchain_type",
    ],
)
