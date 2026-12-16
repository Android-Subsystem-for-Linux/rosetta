"""Mount the read-only submodules that require external build overlays."""

def _gvisor_sandbox_options_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    pb_go = ws_root.get_child("3rdparty/gvisor/sandboxexec/proto/sandbox_options_go_proto/sandbox_options.pb.go")
    rctx.symlink(pb_go, "sandbox_options.pb.go")
    rctx.file(
        "BUILD.bazel",
        'package(default_visibility = ["//visibility:public"])\nexports_files(["sandbox_options.pb.go"])\n',
        executable = False,
    )

_gvisor_sandbox_options_repo = repository_rule(
    implementation = _gvisor_sandbox_options_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _rewrite_gfxstream_build(rctx, src_path, dst_rel, extra_replaces = (), append_text = ""):
    rctx.watch(src_path)
    content = rctx.read(src_path).replace("@//", "@gfxstream//")
    for old, new in extra_replaces:
        content = content.replace(old, new)
    if append_text:
        content = content + "\n" + append_text
    rctx.file(dst_rel, content, executable = False)

_MESA_BUILD_REPLACES = (
    (
        '"@rutabaga//:__subpackages__",',
        "",
    ),
    (
        '"@gfxstream//:gfxstream",',
        '"//visibility:public",',
    ),
    (
        '"python3 $(execpath :',
        '"$(execpath :',
    ),
    (
        "CEREAL_VARIANT=guest python3 $(execpath :",
        "CEREAL_VARIANT=guest $(execpath :",
    ),
    (
        "@glslang//:glslangValidator",
        "@mobileglues//:glslangValidator",
    ),
    (
        'load("@rules_cc//cc:cc_binary.bzl", "cc_binary")',
        'load("@rules_bison//bison:bison.bzl", "bison")\nload("@rules_cc//cc:cc_binary.bzl", "cc_binary")\nload("@rules_cc//cc:cc_import.bzl", "cc_import")\nload("@rules_flex//flex:flex.bzl", "flex")',
    ),
    (
        '"VK_USE_PLATFORM_DISPLAY_KHR",',
        '"VK_USE_PLATFORM_DISPLAY_KHR",\n        "VK_USE_PLATFORM_WAYLAND_KHR",\n        "VK_USE_PLATFORM_XCB_KHR",\n        "VK_USE_PLATFORM_XLIB_KHR",',
    ),
    (
        '"@zlib",',
        '"@@//bazel/overlays:guest_zlib",',
    ),
)

def _gfxstream_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    gfx = ws_root.get_child("3rdparty/gfxstream")

    skip_top = {
        ".git": True,
        ".bazelrc": True,
        "BUILD.bazel": True,
        "MODULE.bazel": True,
        "REPO.bazel": True,
        "build_variables.bzl": True,
        "third_party": True,
    }
    for entry in gfx.readdir():
        if entry.basename in skip_top:
            continue
        rctx.symlink(entry, entry.basename)

    # Upstream gfxstream assumes Clang + lld on Linux; strip lld-only linker
    # flags and GCC-only warnings (-Wshadow on ctor params, -Winvalid-offsetof)
    # so host tests build with GCC + GNU ld on RBE and Linux CI runners.
    _rewrite_gfxstream_build(
        rctx,
        gfx.get_child("build_variables.bzl"),
        "build_variables.bzl",
        extra_replaces = (
            (
                '    "@platforms//os:linux": [\n        "-Werror",\n    ],',
                '    "@platforms//os:linux": [\n        "-Werror",\n        "-Wno-shadow",\n        "-Wno-invalid-offsetof",\n        "-Wno-attributes",\n    ],',
            ),
            (
                '    "@platforms//os:linux": [\n        "-Wl,--warn-backrefs",\n        "-Wl,--warn-backrefs-exclude=*llvm*",\n        "-Wl,--fatal-warnings",\n    ],',
                '    "@platforms//os:linux": [\n        "-Wl,--fatal-warnings",\n    ],',
            ),
        ),
    )

    tp_src = gfx.get_child("third_party")
    rewrite_subpkgs = {
        "android": {
            "BUILD.bazel": (),
        },
        "opengl": {
            "BUILD.bazel": (
                (
                    '"@deqp//:__subpackages__",',
                    "",
                ),
            ),
        },
        "mesa": {
            "BUILD.drm.bazel": (
                (
                    # Matches literal make-variable syntax inside upstream Mesa's BUILD.drm.bazel.
                    # buildifier: disable=make-location
                    '"python3 $(location :',
                    # buildifier: disable=make-location
                    '"$(location :',
                ),
            ),
        },
        "mako": {"BUILD.mako.bazel": ()},
        "markupsafe": {"BUILD.markupsafe.bazel": ()},
        "pyyaml": {"BUILD.pyyaml.bazel": ()},
        "zlib": {"BUILD.bazel": ()},
    }
    for entry in tp_src.readdir():
        name = entry.basename
        if name == "vulkan_docs":
            for sub_entry in entry.readdir():
                rctx.symlink(sub_entry, "third_party/vulkan_docs/" + sub_entry.basename)
            rctx.file(
                "third_party/vulkan_docs/BUILD.bazel",
                'package(default_visibility = ["//visibility:public"])\nexports_files(["xml/vk.xml"])\n',
                executable = False,
            )
            continue
        if name not in rewrite_subpkgs:
            rctx.symlink(entry, "third_party/" + name)
            continue
        sub_rewrites = rewrite_subpkgs[name]
        for sub_entry in entry.readdir():
            sub_name = sub_entry.basename
            dst_rel = "third_party/{}/{}".format(name, sub_name)
            if sub_name in sub_rewrites:
                append_text = ""
                if name in ("android", "opengl") and sub_name == "BUILD.bazel":
                    append_text = """
filegroup(
    name = "all_hdrs",
    srcs = glob(["include/**"]),
    visibility = ["//visibility:public"],
)
"""
                _rewrite_gfxstream_build(
                    rctx,
                    sub_entry,
                    dst_rel,
                    extra_replaces = sub_rewrites[sub_name],
                    append_text = append_text,
                )
            else:
                rctx.symlink(sub_entry, dst_rel)

    rctx.file(
        "BUILD.bazel",
        """load("@rules_license//rules:license.bzl", "license")

package_group(
    name = "gfxstream",
    packages = ["public"],
)

package(
    default_applicable_licenses = [":gfxstream_license"],
    default_visibility = ["//visibility:public"],
)

exports_files(["LICENSE"])

license(
    name = "gfxstream_license",
    package_name = "gfxstream",
    copyright_notice = "Copyright 2024 - The Android Open Source Project",
    license_kinds = [
        "@rules_license//licenses/spdx:Apache-2.0",
        "@rules_license//licenses/spdx:BSD-3-Clause",
        "@rules_license//licenses/spdx:ISC",
        "@rules_license//licenses/spdx:MIT",
    ],
    license_text = "LICENSE",
    package_url = "https://android.googlesource.com/platform/hardware/google/gfxstream/",
    visibility = ["//visibility:public"],
)

licenses(["notice"])
""",
        executable = False,
    )

_gfxstream_repo = repository_rule(
    implementation = _gfxstream_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _mesa_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    mesa = ws_root.get_child("3rdparty/mesa")

    skip_top = {
        ".git": True,
        "BUILD.bazel": True,
        "MODULE.bazel": True,
        "REPO.bazel": True,
    }
    for entry in mesa.readdir():
        if entry.basename in skip_top:
            continue
        rctx.symlink(entry, entry.basename)

    frag_path = rctx.path(rctx.attr._mesa_linux_vulkan_frag)
    zink_frag_path = rctx.path(rctx.attr._mesa_linux_zink_frag)
    rctx.watch(frag_path)
    rctx.watch(zink_frag_path)
    zink_frag = rctx.read(zink_frag_path).replace(
        "@@MESA_ZINK_DRIVER_DIR@@",
        rctx.attr.zink_driver_dir,
    )
    append_text = rctx.read(frag_path) + "\n" + zink_frag
    _rewrite_gfxstream_build(
        rctx,
        ws_root.get_child("3rdparty/gfxstream/third_party/mesa/BUILD.mesa.bazel"),
        "BUILD.bazel",
        extra_replaces = _MESA_BUILD_REPLACES,
        append_text = append_text,
    )

_mesa_repo = repository_rule(
    implementation = _mesa_impl,
    attrs = {
        "zink_driver_dir": attr.string(mandatory = True),
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_mesa_linux_vulkan_frag": attr.label(
            default = Label("//bazel/overlays:mesa_linux_vulkan.BUILD.frag"),
        ),
        "_mesa_linux_zink_frag": attr.label(
            default = Label("//bazel/overlays:mesa_linux_zink.BUILD.frag"),
        ),
    },
)

def _box64_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    box64 = ws_root.get_child("3rdparty/box64")
    for entry in ("LICENSE", "CMakeLists.txt", "rebuild_wrappers.py", "src", "system", "tests", "tools", "x64lib"):
        rctx.symlink(box64.get_child(entry), entry)
    rctx.symlink(rctx.path(rctx.attr._build_file), "BUILD.bazel")

_box64_repo = repository_rule(
    implementation = _box64_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_build_file": attr.label(default = Label("//bazel/overlays:box64.BUILD.bazel")),
    },
)

def _submodules_ext_impl(mctx):
    zink_driver_dir = ""
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.mesa:
            if zink_driver_dir:
                fail("submodules.mesa may only be declared once")
            zink_driver_dir = tag.zink_driver_dir
    if not zink_driver_dir:
        fail("submodules.mesa(zink_driver_dir = ...) is required")
    _gvisor_sandbox_options_repo(name = "gvisor_sandbox_options")
    _gfxstream_repo(name = "gfxstream")
    _mesa_repo(
        name = "mesa",
        zink_driver_dir = zink_driver_dir,
    )
    _box64_repo(name = "box64_src")
    return mctx.extension_metadata(reproducible = True)

submodules = module_extension(
    implementation = _submodules_ext_impl,
    tag_classes = {
        "mesa": tag_class(attrs = {
            "zink_driver_dir": attr.string(mandatory = True),
        }),
    },
)
