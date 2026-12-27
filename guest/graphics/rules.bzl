"""Starlark rule packing the guest graphics runtime bundle with parallel per-ELF strip/audit."""

load("//bazel/rules:erofs_image.bzl", "ErofsLayerInfo")
load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")
load("//bazel/rules:staging.bzl", "expect_single_file")

_SYSROOT_RTS = [
    ("libc++.so.1", "usr/lib/llvm-18/lib/libc++.so.1.0"),
    ("libc++abi.so.1", "usr/lib/llvm-18/lib/libc++abi.so.1.0"),
    ("libunwind.so.1", "usr/lib/llvm-18/lib/libunwind.so.1.0"),
    ("libwayland-client.so.0", "usr/lib/aarch64-linux-gnu/libwayland-client.so.0.22.0"),
    ("libffi.so.8", "usr/lib/aarch64-linux-gnu/libffi.so.8.1.4"),
    ("libz.so.1", "usr/lib/aarch64-linux-gnu/libz.so.1"),
]

# Isolated ARM64 Vulkan/Wayland/X11/XCB runtime closure for Box64 (BOX64_LD_LIBRARY_PATH)
# and fallback RPATH of Zink/Vulkan WSI in minimal Wayland-only containers.
_XTA64_SYSROOT_RTS = [
    "libvulkan.so.1",
    "libwayland-cursor.so.0",
    "libwayland-egl.so.1",
    "libwayland-server.so.0",
    "libX11.so.6",
    "libX11-xcb.so.1",
    "libXext.so.6",
    "libXfixes.so.3",
    "libXrender.so.1",
    "libXxf86vm.so.1",
    "libXau.so.6",
    "libXdmcp.so.6",
    "libxcb.so.1",
    "libxcb-glx.so.0",
    "libxcb-dri3.so.0",
    "libxcb-present.so.0",
    "libxcb-sync.so.1",
    "libxcb-xfixes.so.0",
    "libxcb-shm.so.0",
    "libxcb-randr.so.0",
    "libxcb-render.so.0",
    "libxcb-shape.so.0",
    "libxcb-composite.so.0",
    "libxcb-res.so.0",
    "libxcb-cursor.so.0",
    "libxcb-render-util.so.0",
    "libxcb-image.so.0",
    "libxcb-util.so.1",
    "libxshmfence.so.1",
    "libbsd.so.0",
    "libmd.so.0",
    "libva.so.2",
    "libva-drm.so.2",
    "libva-wayland.so.2",
]

def _strip_audit_one(ctx, py3, ndk, src, dst_name, rel_dir, role):
    rel_dst = rel_dir + "/" + dst_name
    out_elf = ctx.actions.declare_file(ctx.label.name + "_elfs/" + rel_dst)
    spec_file = ctx.actions.declare_file(ctx.label.name + "_elfs/" + rel_dst + ".spec.json")
    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "strip": ndk.llvm_strip.path,
            "readelf": ndk.llvm_readelf.path,
            "src": src.path,
            "dst": out_elf.path,
            "name": dst_name,
            "role": role,
        }),
    )
    args = ctx.actions.args()
    args.add(ctx.file._packer)
    args.add("strip-audit")
    args.add(spec_file)
    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._packer,
                ctx.file._elf_audit,
                ctx.file._stage_bundle,
                spec_file,
                ndk.llvm_strip,
                ndk.llvm_readelf,
                src,
            ],
            transitive = [ndk.llvm_runtime_libs],
        ),
        tools = [py3.files],
        outputs = [out_elf],
        env = {"PYTHONPATH": "."},
        mnemonic = "StripAuditGuestElf",
        progress_message = "Stripping and auditing guest ELF %s" % dst_name,
    )
    return rel_dst, out_elf

def _strip_audit_sysroot_one(ctx, py3, ndk, name, rel_src, rel_dir):
    rel_dst = rel_dir + "/" + name
    out_elf = ctx.actions.declare_file(ctx.label.name + "_sysroot/" + rel_dst)
    spec_file = ctx.actions.declare_file(ctx.label.name + "_sysroot/" + rel_dst + ".spec.json")
    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "strip": ndk.llvm_strip.path,
            "readelf": ndk.llvm_readelf.path,
            "sysroot_dir": ctx.file._sysroot_marker.dirname,
            "rel_src": rel_src,
            "dst": out_elf.path,
            "name": name,
        }),
    )
    args = ctx.actions.args()
    args.add(ctx.file._packer)
    args.add("sysroot-one")
    args.add(spec_file)
    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._packer,
                ctx.file._elf_audit,
                ctx.file._stage_bundle,
                spec_file,
                ndk.llvm_strip,
                ndk.llvm_readelf,
                ctx.file._sysroot_marker,
            ] + ctx.files._sysroot,
            transitive = [ndk.llvm_runtime_libs],
        ),
        tools = [py3.files],
        outputs = [out_elf],
        env = {"PYTHONPATH": "."},
        mnemonic = "StripAuditGraphicsSysrootElf",
        progress_message = "Stripping and auditing guest sysroot ELF %s" % name,
    )
    return rel_dst, out_elf

def _graphics_assets_bundle_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk

    staged_files = {}
    staged_inputs = []

    rel_dst, out_elf = _strip_audit_one(
        ctx,
        py3,
        ndk,
        ctx.file.mobileglues,
        "libmobileglues.so",
        "lib/private",
        "private",
    )
    staged_files[rel_dst] = out_elf.path
    staged_inputs.append(out_elf)

    for attr_dict, rel_dir, role in (
        (ctx.attr.private_libs, "lib/private", "private"),
        (ctx.attr.zink_libs, "lib/zink/private", "zink"),
        (ctx.attr.bin_exes, "bin", "bin"),
    ):
        for target, dst_name in sorted(attr_dict.items(), key = lambda item: item[1]):
            src = expect_single_file(target, "graphics_assets_bundle")
            rel_dst, out_elf = _strip_audit_one(ctx, py3, ndk, src, dst_name, rel_dir, role)
            staged_files[rel_dst] = out_elf.path
            staged_inputs.append(out_elf)

    for name, rel_src in _SYSROOT_RTS:
        rel_dst, out_elf = _strip_audit_sysroot_one(ctx, py3, ndk, name, rel_src, "lib/private")
        staged_files[rel_dst] = out_elf.path
        staged_inputs.append(out_elf)

    for soname in _XTA64_SYSROOT_RTS:
        rel_src = "usr/lib/aarch64-linux-gnu/" + soname
        rel_dst, out_elf = _strip_audit_sysroot_one(ctx, py3, ndk, soname, rel_src, "lib/xta64")
        staged_files[rel_dst] = out_elf.path
        staged_inputs.append(out_elf)

    license_map = {}
    license_inputs = []
    for target, dst_name in sorted(ctx.attr.license_files.items(), key = lambda item: item[1]):
        f = expect_single_file(target, "graphics_assets_bundle")
        license_map[dst_name] = f.path
        license_inputs.append(f)

    out_dir = ctx.actions.declare_directory(ctx.label.name)
    manifest_file = ctx.actions.declare_file(ctx.label.name + ".manifest.json")
    spec_file = ctx.actions.declare_file(ctx.label.name + ".spec.json")

    # buildifier: disable=attr-licenses - JSON payload key, not a Bazel rule attribute.
    pack_spec = {
        "staged_files": staged_files,
        "config_json": ctx.file.config_json.path,
        "licenses": license_map,
        "out_dir": out_dir.path,
        "manifest_out": manifest_file.path,
    }
    ctx.actions.write(
        output = spec_file,
        content = json.encode(pack_spec),
    )

    args = ctx.actions.args()
    args.add(ctx.file._packer)
    args.add("pack")
    args.add(spec_file)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(
            direct = [
                ctx.file._packer,
                ctx.file._elf_audit,
                ctx.file._stage_bundle,
                spec_file,
                ctx.file.config_json,
            ] + staged_inputs + license_inputs,
        ),
        tools = [py3.files],
        outputs = [out_dir, manifest_file],
        env = {"PYTHONPATH": "."},
        mnemonic = "PackGraphicsAssets",
        progress_message = "Assembling guest graphics runtime bundle",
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
        bin_exes = attr.label_keyed_string_dict(default = {}, allow_files = True),
        config_json = attr.label(mandatory = True, allow_single_file = True),
        license_files = attr.label_keyed_string_dict(mandatory = True, allow_files = True),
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
