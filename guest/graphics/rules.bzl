"""Starlark rule packing the guest graphics runtime bundle as an EROFS layer."""

load("//bazel/rules:erofs_image.bzl", "ErofsLayerInfo")
load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")
load("//bazel/rules:staging.bzl", "expect_single_file")

def _collect_single_files(attr_dict, inputs):
    mapping = {}
    for target, dst_name in attr_dict.items():
        f = expect_single_file(target, "graphics_assets_bundle")
        mapping[dst_name] = f.path
        inputs.append(f)
    return mapping

def _graphics_assets_bundle_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest_file = ctx.actions.declare_file(ctx.label.name + ".manifest.json")
    spec_file = ctx.actions.declare_file(ctx.label.name + ".spec.json")

    static_map = {}
    prefix = ctx.label.package + "/assets/"
    for f in ctx.files.static_assets:
        p = f.short_path
        if not p.startswith(prefix):
            fail("static asset {} does not start with {}".format(p, prefix))
        static_map[p[len(prefix):]] = f.path

    inputs = [
        ctx.file._packer,
        ctx.file._elf_audit,
        ctx.file._stage_bundle,
        spec_file,
        ndk.llvm_strip,
        ndk.llvm_readelf,
        ctx.file._sysroot_marker,
        ctx.file.mobileglues,
        ctx.file.config_json,
    ] + ctx.files._sysroot + ctx.files.static_assets

    private_map = _collect_single_files(ctx.attr.private_libs, inputs)
    zink_map = _collect_single_files(ctx.attr.zink_libs, inputs)
    dri_map = _collect_single_files(ctx.attr.dri_libs, inputs)
    bin_map = _collect_single_files(ctx.attr.bin_exes, inputs)
    license_map = _collect_single_files(ctx.attr.license_files, inputs)

    # buildifier: disable=attr-licenses - JSON payload key, not a Bazel rule attribute.
    spec = {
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
        "static_assets": static_map,
    }
    ctx.actions.write(
        output = spec_file,
        content = json.encode(spec),
    )

    args = ctx.actions.args()
    args.add(ctx.file._packer)
    args.add(spec_file)
    args.add_all([out_dir], expand_directories = False)
    args.add(manifest_file)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = inputs, transitive = [ndk.llvm_tool_files]),
        tools = [py3.files],
        outputs = [out_dir, manifest_file],
        env = {"PYTHONPATH": "."},
        mnemonic = "PackGraphicsAssets",
        progress_message = "Packing and auditing guest graphics runtime assets",
    )
    return [
        DefaultInfo(files = depset([out_dir])),
        ErofsLayerInfo(
            files = [],
            trees = [(out_dir, "")],
            manifests = [manifest_file],
            executables = [],
            executable_prefixes = [],
            symlinks = {},
            empty_dirs = [],
            inputs = depset([out_dir, manifest_file]),
            validations = depset(),
        ),
    ]

graphics_assets_bundle = rule(
    implementation = _graphics_assets_bundle_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        mobileglues = attr.label(mandatory = True, allow_single_file = True),
        private_libs = attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        zink_libs = attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        dri_libs = attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        bin_exes = attr.label_keyed_string_dict(default = {}, allow_files = True),
        config_json = attr.label(mandatory = True, allow_single_file = True),
        license_files = attr.label_keyed_string_dict(mandatory = True, allow_files = True),
        static_assets = attr.label_list(mandatory = True, allow_files = True),
        _packer = attr.label(default = Label("//guest/graphics:pack_bundle.py"), allow_single_file = True),
        _elf_audit = attr.label(default = Label("//bazel/rules:elf_audit.py"), allow_single_file = True),
        _stage_bundle = attr.label(default = Label("//bazel/rules:stage_bundle.py"), allow_single_file = True),
        _sysroot = attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot")),
        _sysroot_marker = attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot_marker"), allow_single_file = True),
    ),
    toolchains = [
        "//bazel/toolchains/ndk:tools_toolchain_type",
    ],
)
