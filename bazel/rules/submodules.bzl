"""Mount read-only submodules requiring external build overlays or git metadata."""

def _run_git(rctx, git_bin, repo_dir, args):
    res = rctx.execute([git_bin, "-C", str(repo_dir)] + args)
    if res.return_code != 0:
        fail("git {} in {} failed (exit {}): {}".format(
            " ".join(args),
            repo_dir,
            res.return_code,
            (res.stderr or res.stdout).strip(),
        ))
    return res.stdout.strip()

def _watch_git_dir(rctx, git_dir, common_dir):
    head_path = git_dir.get_child("HEAD")
    rctx.watch(head_path)
    if head_path.exists:
        head_text = rctx.read(head_path).strip()
        if head_text.startswith("ref: "):
            ref_rel = head_text[len("ref: "):].strip()
            rctx.watch(common_dir.get_child(ref_rel))
            if str(common_dir) != str(git_dir):
                rctx.watch(git_dir.get_child(ref_rel))
    rctx.watch(common_dir.get_child("packed-refs"))
    rctx.watch(common_dir.get_child("refs/tags"))
    rctx.watch(common_dir.get_child("shallow"))

def _git_metadata_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    repo_dir = ws_root.get_child(rctx.attr.path)
    rctx.watch(repo_dir.get_child(".git"))

    git_bin = rctx.which("git")
    if not git_bin:
        fail("git executable not found on PATH while resolving metadata for {}".format(rctx.attr.path))

    git_dir = rctx.path(_run_git(rctx, git_bin, repo_dir, ["rev-parse", "--absolute-git-dir"]))
    commondir_file = git_dir.get_child("commondir")
    rctx.watch(commondir_file)
    if commondir_file.exists:
        common_dir = rctx.path(
            _run_git(rctx, git_bin, repo_dir, ["rev-parse", "--path-format=absolute", "--git-common-dir"]),
        )
    else:
        common_dir = git_dir
    _watch_git_dir(rctx, git_dir, common_dir)

    raw_tag = _run_git(
        rctx,
        git_bin,
        repo_dir,
        ["describe", "--tags", "--match", rctx.attr.tag_match, "--abbrev=0"],
    )
    prefix = rctx.attr.tag_strip_prefix
    if prefix:
        if not raw_tag.startswith(prefix):
            fail("git tag {} in {} does not start with expected prefix {}".format(
                raw_tag,
                rctx.attr.path,
                prefix,
            ))
        version = raw_tag[len(prefix):]
    else:
        version = raw_tag
    if not version:
        fail("resolved empty version from git tag {} in {}".format(raw_tag, rctx.attr.path))

    commit_full = _run_git(rctx, git_bin, repo_dir, ["rev-parse", "HEAD"])
    if len(commit_full) < rctx.attr.commit_length:
        fail("resolved invalid commit SHA {} in {}".format(commit_full, rctx.attr.path))
    commit = commit_full[:rctx.attr.commit_length]
    commit_time = _run_git(rctx, git_bin, repo_dir, ["log", "-1", "--format=%cI"])
    if not commit_time:
        fail("resolved empty commit time in {}".format(rctx.attr.path))

    rctx.file(
        "BUILD.bazel",
        'package(default_visibility = ["//visibility:public"])\nexports_files(["metadata.bzl"])\n',
        executable = False,
    )
    rctx.file(
        "metadata.bzl",
        (
            '"""Deterministic Git tag, commit, and timestamp metadata extracted from {path}."""\n\n' +
            "GIT_VERSION = {version}\n" +
            "GIT_COMMIT = {commit}\n" +
            "GIT_COMMIT_TIME = {commit_time}\n"
        ).format(
            path = rctx.attr.path,
            version = json.encode(version),
            commit = json.encode(commit),
            commit_time = json.encode(commit_time),
        ),
        executable = False,
    )

_git_metadata_repo = repository_rule(
    implementation = _git_metadata_impl,
    local = True,
    attrs = {
        "path": attr.string(mandatory = True),
        "tag_match": attr.string(mandatory = True),
        "tag_strip_prefix": attr.string(default = ""),
        "commit_length": attr.int(default = 7),
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _gvisor_sandbox_options_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    pb_go = ws_root.get_child("3rdparty/gvisor/sandboxexec/proto/sandbox_options_go_proto/sandbox_options.pb.go")
    rctx.watch(pb_go)
    rctx.symlink(pb_go, "sandbox_options.pb.go")
    rctx.file(
        "BUILD.bazel",
        'package(default_visibility = ["//visibility:public"])\nexports_files(["sandbox_options.pb.go"])\n',
        executable = False,
    )

_gvisor_sandbox_options_repo = repository_rule(
    implementation = _gvisor_sandbox_options_impl,
    local = True,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _rewrite_gfxstream_build(rctx, src_path, dst_rel, extra_replaces = (), append_text = ""):
    rctx.watch(src_path)
    content = rctx.read(src_path).replace("@//", "@gfxstream//")
    for old, new in extra_replaces:
        if old not in content:
            fail("submodules rewrite in {} did not match expected snippet:\n{}".format(src_path, old))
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
    (
        '          "--prefix gfxstream_vk " +\n          "--beta false",\n',
        '          "--prefix gfxstream_vk",\n',
    ),
    (
        ' --beta false"',
        '"',
    ),
    (
        """rust_library(
    name = "magma_gpu_rs",
    srcs = glob(["src/virtio/magma-gpu-rs/lib/**/*.rs"]),
    crate_name = "magma_gpu",
    edition = "2021",
    proc_macro_deps = [
        "@mesa_crate_deps//:remain",
    ],
    deps = [
        "@mesa_crate_deps//:cfg-if",
        "@mesa_crate_deps//:libc",
        "@mesa_crate_deps//:log",
        "@mesa_crate_deps//:rustix",
        "@mesa_crate_deps//:thiserror",
        "@mesa_crate_deps//:zerocopy",
    ] + select({
        # The Darwin backend is Mach IPC, and mach2 only builds on Apple.
        "@platforms//os:macos": [
            "@mesa_crate_deps//:mach2",
        ],
        "//conditions:default": [],
    }),
)""",
        """alias(
    name = "magma_gpu_rs",
    actual = "@crates//:magma-gpu",
)""",
    ),
    (
        '"@mesa_crate_deps//:libc",',
        '"@crates//:libc",',
    ),
    (
        '"@mesa_crate_deps//:log",',
        '"@crates//:log",',
    ),
    (
        '        "src/gfxstream/aemu/ring_buffer.cpp",\n',
        "",
    ),
    (
        '        "src/gfxstream/guest/vulkan_enc/Resources.cpp",\n        "src/gfxstream/guest/vulkan_enc/Resources.h",\n',
        "",
    ),
    (
        '        "src/compiler/nir/nir_downgrade_pls_vars.c",\n',
        "",
    ),
    (
        '        "src/compiler/nir/nir_opt_generate_bfi.c",\n',
        "",
    ),
    (
        '        "src/compiler/nir/nir_split_var_copies.c",\n',
        "",
    ),
    (
        '        "src/compiler/nir/nir_sweep.c",\n',
        '        "src/compiler/nir/nir_sweep.c",\n        "src/compiler/nir/nir_tex.c",\n',
    ),
    (
        '        "src/compiler/spirv/vtn_amd.c",\n',
        '        "src/compiler/spirv/vtn_amd.c",\n        "src/compiler/spirv/vtn_asm.c",\n',
    ),
    (
        '        "src/compiler/spirv/vtn_cmat.c",\n',
        '        "src/compiler/spirv/vtn_cmat.c",\n        "src/compiler/spirv/vtn_constants.c",\n',
    ),
    (
        '        ":gen_vtn_generator_ids_h",\n',
        '        ":gen_vtn_asm_y_h",\n        ":gen_vtn_generator_ids_h",\n        ":src/compiler/spirv/vtn_asm_l",\n        ":src/compiler/spirv/vtn_asm_y",\n',
    ),
    (
        '        "src/compiler/spirv/vtn_private.h",\n',
        '        "src/compiler/spirv/vtn_asm_support.h",\n        "src/compiler/spirv/vtn_private.h",\n',
    ),
    (
        '        "src/util/texcompress_astc_luts_wrap.cpp",\n',
        '        "src/util/texcompress_astc_luts_wrap.cpp",\n        "src/util/texcompress_etc.c",\n',
    ),
    (
        '        "src/util/texcompress_astc_luts_wrap.h",\n',
        '        "src/util/texcompress_astc_luts_wrap.h",\n        "src/util/texcompress_etc.h",\n',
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
    glcpp_frag_path = rctx.path(rctx.attr._mesa_glcpp_frag)
    zink_frag_path = rctx.path(rctx.attr._mesa_linux_zink_frag)
    rctx.watch(frag_path)
    rctx.watch(glcpp_frag_path)
    rctx.watch(zink_frag_path)
    zink_frag = rctx.read(zink_frag_path).replace(
        "@@MESA_ZINK_DRIVER_DIR@@",
        rctx.attr.zink_driver_dir,
    )
    append_text = rctx.read(frag_path) + "\n" + rctx.read(glcpp_frag_path) + "\n" + zink_frag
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
        "_mesa_glcpp_frag": attr.label(
            default = Label("//bazel/overlays:mesa_glcpp.BUILD.frag"),
        ),
        "_mesa_linux_vulkan_frag": attr.label(
            default = Label("//bazel/overlays:mesa_linux_vulkan.BUILD.frag"),
        ),
        "_mesa_linux_zink_frag": attr.label(
            default = Label("//bazel/overlays:mesa_linux_zink.BUILD.frag"),
        ),
    },
)

def _mobileglues_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    mg = ws_root.get_child("3rdparty/mobileglues")

    skip_top = {
        ".git": True,
        "BUILD.bazel": True,
        "MODULE.bazel": True,
        "REPO.bazel": True,
    }
    for entry in mg.readdir():
        if entry.basename in skip_top:
            continue
        rctx.symlink(entry, entry.basename)

    build_path = rctx.path(rctx.attr._build_file)
    rctx.watch(build_path)
    rctx.file("BUILD.bazel", rctx.read(build_path), executable = False)

_mobileglues_repo = repository_rule(
    implementation = _mobileglues_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_build_file": attr.label(
            default = Label("//bazel/overlays:mobileglues.BUILD.bazel"),
        ),
    },
)

def _submodules_ext_impl(mctx):
    zink_driver_dir = ""
    git_metadata_tags = {}
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.mesa:
            if zink_driver_dir:
                fail("submodules.mesa may only be declared once")
            zink_driver_dir = tag.zink_driver_dir
        for tag in mod.tags.git_metadata:
            if tag.name in git_metadata_tags:
                fail("duplicate submodules.git_metadata name: {}".format(tag.name))
            git_metadata_tags[tag.name] = tag
    if not zink_driver_dir:
        fail("submodules.mesa(zink_driver_dir = ...) is required")
    _gvisor_sandbox_options_repo(name = "gvisor_sandbox_options")
    _gfxstream_repo(name = "gfxstream")
    _mesa_repo(
        name = "mesa",
        zink_driver_dir = zink_driver_dir,
    )
    _mobileglues_repo(name = "mobileglues")
    for name, tag in git_metadata_tags.items():
        _git_metadata_repo(
            name = name,
            path = tag.path,
            tag_match = tag.tag_match,
            tag_strip_prefix = tag.tag_strip_prefix,
            commit_length = tag.commit_length,
        )
    return mctx.extension_metadata(reproducible = True)

submodules = module_extension(
    implementation = _submodules_ext_impl,
    tag_classes = {
        "git_metadata": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "path": attr.string(mandatory = True),
            "tag_match": attr.string(mandatory = True),
            "tag_strip_prefix": attr.string(default = ""),
            "commit_length": attr.int(default = 7),
        }),
        "mesa": tag_class(attrs = {
            "zink_driver_dir": attr.string(mandatory = True),
        }),
    },
)
