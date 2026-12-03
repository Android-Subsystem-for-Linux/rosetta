"""Starlark rule packing the guest graphics runtime bundle and Android assets tree."""

def _graphics_assets_bundle_impl(ctx):
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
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

    license_map = {}
    for target, dst_name in ctx.attr.licenses.items():
        files = target.files.to_list()
        if len(files) != 1:
            fail("expected 1 file from {}, got {}".format(target.label, len(files)))
        license_map[dst_name] = files[0].path

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "clang": ctx.file._clang.path,
            "lld": ctx.file._lld.path,
            "strip": ctx.file._strip.path,
            "readelf": ctx.file._readelf.path,
            "nm": ctx.file._nm.path,
            "sysroot_dir": ctx.file._sysroot_marker.dirname,
            "mobileglues": ctx.file.mobileglues.path,
            "wlroots_rosetta": ctx.file.wlroots_rosetta.path,
            "private_libs": private_map,
            "config_json": ctx.file.config_json.path,
            "wayland_xml": ctx.file.wayland_xml.path,
            "licenses": license_map,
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
        ctx.file._clang,
        ctx.file._lld,
        ctx.file._strip,
        ctx.file._readelf,
        ctx.file._nm,
        ctx.file._sysroot_marker,
        ctx.file.mobileglues,
        ctx.file.wlroots_rosetta,
        ctx.file.config_json,
        ctx.file.wayland_xml,
    ] + ctx.files._all_llvm + ctx.files._sysroot + ctx.files.static_assets
    for t in ctx.attr.private_libs:
        inputs.extend(t.files.to_list())
    for t in ctx.attr.licenses:
        inputs.extend(t.files.to_list())

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(direct = inputs),
        outputs = [out_dir],
        mnemonic = "PackGraphicsAssets",
        progress_message = "Packing and auditing guest graphics runtime assets",
    )
    return [DefaultInfo(files = depset([out_dir]))]

graphics_assets_bundle = rule(
    implementation = _graphics_assets_bundle_impl,
    attrs = {
        "mobileglues": attr.label(mandatory = True, allow_single_file = True),
        "wlroots_rosetta": attr.label(mandatory = True, allow_single_file = True),
        "private_libs": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "config_json": attr.label(mandatory = True, allow_single_file = True),
        "wayland_xml": attr.label(mandatory = True, allow_single_file = True),
        "licenses": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        "static_assets": attr.label_list(mandatory = True, allow_files = True),
        "_packer": attr.label(default = Label("//guest/graphics:pack_bundle.py"), allow_single_file = True),
        "_clang": attr.label(default = Label("@rosetta_ndk_tools//:clang"), allow_single_file = True),
        "_lld": attr.label(default = Label("@rosetta_ndk_tools//:lld"), allow_single_file = True),
        "_strip": attr.label(default = Label("@rosetta_ndk_tools//:llvm_strip"), allow_single_file = True),
        "_readelf": attr.label(default = Label("@rosetta_ndk_tools//:llvm_readelf"), allow_single_file = True),
        "_nm": attr.label(default = Label("@rosetta_ndk_tools//:llvm_nm"), allow_single_file = True),
        "_all_llvm": attr.label(default = Label("@rosetta_ndk_tools//:all_llvm_files")),
        "_sysroot": attr.label(default = Label("@winsys_guest_sysroot//:sysroot")),
        "_sysroot_marker": attr.label(default = Label("@winsys_guest_sysroot//:sysroot_marker"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
