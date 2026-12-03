"""Bzlmod extension mounting read-only 3rdparty submodules and arcane offline dependency caches."""

_PNPM_12_22_0 = {
    "darwin-arm64": (
        "https://registry.npmjs.org/@pnpm/exe.darwin-arm64/-/exe.darwin-arm64-12.22.0.tgz",
        "sha512-CU0m1tFFVW2QD2PDVTsdejYGoPzhMq04l/MnwhpCuM2iBXkMXqV52kH24U5A2SYULV4Y/TTYsKL5InKZblVNvw==",
    ),
    "darwin-x64": (
        "https://registry.npmjs.org/@pnpm/exe.darwin-x64/-/exe.darwin-x64-12.22.0.tgz",
        "sha512-XjVoliuAZjcyQJVymR+n3xmkw3SBME3Sg7wjKBTNbOaTGe3RLIkXt8D9YXOoSnET8gyhQrY8fwThFT+Ki6IVNw==",
    ),
    "linux-arm64": (
        "https://registry.npmjs.org/@pnpm/exe.linux-arm64/-/exe.linux-arm64-12.22.0.tgz",
        "sha512-1MZ3GfFCFckquAJP6WZ985Lrd5MP5YNA7vPZH79W+1QVzwl55fVMdsAOczdGnFeU4jqMwERnk129/1g9zYxhDw==",
    ),
    "linux-x64": (
        "https://registry.npmjs.org/@pnpm/exe.linux-x64/-/exe.linux-x64-12.22.0.tgz",
        "sha512-iBAZAYCYoow6g0aObKmprKkIBGO72mK4KFfqIrY7jIdHRkAbN67tcN0zgaPE39UAEdMcrkLhLwEml+VMxf8h8Q==",
    ),
    "win32-arm64": (
        "https://registry.npmjs.org/@pnpm/exe.win32-arm64/-/exe.win32-arm64-12.22.0.tgz",
        "sha512-eMJWsyECSWxhGDQwPokhES8dJX0dsu7E0tUfhxAaUnFxX7oBKKNS7kBY9yY75sNq4CmMNLjhOtBwrVjd3bQ1Hg==",
    ),
    "win32-x64": (
        "https://registry.npmjs.org/@pnpm/exe.win32-x64/-/exe.win32-x64-12.22.0.tgz",
        "sha512-d0D0GIiDkdiUiENlz3sMOR3arSsApaXtBZl2+rDwbwtQJ5IIBopf4KVTSZDPr09yl2NUVglCS5roveGKpYCWOg==",
    ),
}

def _host_pnpm_key(rctx):
    os_name = rctx.os.name.lower()
    arch = rctx.os.arch.lower()
    if "mac" in os_name or "darwin" in os_name:
        os_part = "darwin"
    elif "win" in os_name:
        os_part = "win32"
    elif "linux" in os_name:
        os_part = "linux"
    else:
        fail("unsupported host OS for pnpm: " + rctx.os.name)

    if arch in ("aarch64", "arm64"):
        arch_part = "arm64"
    elif arch in ("amd64", "x86_64"):
        arch_part = "x64"
    else:
        fail("unsupported host arch for pnpm: " + rctx.os.arch)

    return os_part + "-" + arch_part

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

def _arcane_src_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    arcane = ws_root.get_child("3rdparty/arcane")
    for entry in (
        "backend",
        "cli",
        "types",
        "frontend",
        "package.json",
        "pnpm-lock.yaml",
        "pnpm-workspace.yaml",
        "vite.config.ts",
        "go.work",
        "go.work.sum",
    ):
        rctx.symlink(arcane.get_child(entry), entry)
    rctx.file(
        "BUILD.bazel",
        """package(default_visibility = ["//visibility:public"])

exports_files([
    "frontend/package.json",
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "vite.config.ts",
])

filegroup(
    name = "frontend_srcs",
    srcs = glob(
        [
            "frontend/**",
            "package.json",
            "pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            "vite.config.ts",
        ],
        exclude = [
            "**/node_modules/**",
            "frontend/.svelte-kit/**",
            "frontend/build/**",
            "frontend/src/lib/paraglide/**",
            "frontend/project.inlang/cache/**",
        ],
    ),
)

filegroup(
    name = "backend_srcs",
    srcs = glob(
        [
            "backend/**",
            "cli/**",
            "types/**",
            "go.work",
            "go.work.sum",
        ],
        exclude = [
            "backend/frontend/dist/**",
        ],
    ),
)
""",
        executable = False,
    )

_arcane_src_repo = repository_rule(
    implementation = _arcane_src_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _pack_tar(rctx, python, src_dir, out_tar, exclude_dirs = ()):
    script = """import os, sys, tarfile
src_dir, out_tar = sys.argv[1], sys.argv[2]
excludes = set(sys.argv[3:])
def _filter(ti):
    parts = set(ti.name.replace('\\\\', '/').split('/'))
    if parts & excludes:
        return None
    return ti
with tarfile.open(out_tar, "w") as tf:
    tf.add(src_dir, arcname=".", filter=_filter)
"""
    res = rctx.execute([python, "-c", script, str(src_dir), str(out_tar)] + list(exclude_dirs))
    if res.return_code != 0:
        fail("failed to pack {} into {}: {}".format(src_dir, out_tar, res.stderr))

def _arcane_pnpm_store_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    arcane = ws_root.get_child("3rdparty/arcane")
    is_win = "win" in rctx.os.name.lower()
    exe = ".exe" if is_win else ""
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("python3 is required to pack arcane offline pnpm store")

    key = _host_pnpm_key(rctx)
    url, integrity = _PNPM_12_22_0[key]
    rctx.download_and_extract(
        url = url,
        integrity = integrity,
        output = "_pnpm_pkg",
    )

    pnpm_src = rctx.path("_pnpm_pkg/package/pnpm" + exe)
    pnpm_dst = rctx.path("bin/pnpm" + exe)
    copy_script = "import os, shutil, sys; os.makedirs(os.path.dirname(sys.argv[2]), exist_ok=True); shutil.copy2(sys.argv[1], sys.argv[2])"
    res = rctx.execute([python, "-c", copy_script, str(pnpm_src), str(pnpm_dst)])
    if res.return_code != 0:
        fail("failed to copy pnpm binary: " + res.stderr)

    # Copy lock & manifest files to an isolated temp workspace and populate offline pnpm store.
    for rel in ("package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "frontend/package.json"):
        src = arcane.get_child(rel)
        rctx.watch(src)
        rctx.file("_work/" + rel, rctx.read(src), executable = False)

    store_dir = rctx.path("_store")
    home_dir = rctx.path("_home")
    rctx.file("_home/.keep", "", executable = False)
    res = rctx.execute(
        [
            str(pnpm_dst),
            "fetch",
            "--frozen-lockfile",
            "--store-dir",
            str(store_dir),
            "--filter",
            "./frontend...",
        ],
        working_directory = "_work",
        environment = {
            "HOME": str(home_dir),
            "CI": "true",
            "PNPM_MANAGE_PACKAGE_MANAGER_VERSIONS": "false",
        },
        timeout = 600,
    )
    if res.return_code != 0:
        fail("arcane pnpm fetch failed:\n{}\n{}".format(res.stdout, res.stderr))

    _pack_tar(rctx, python, store_dir, rctx.path("store.tar"), exclude_dirs = ("dir-clone-cache",))
    rctx.delete("_pnpm_pkg")
    rctx.delete("_work")
    rctx.delete("_store")
    rctx.delete("_home")

    rctx.file(
        "BUILD.bazel",
        """package(default_visibility = ["//visibility:public"])

exports_files([
    "bin/pnpm{exe}",
    "store.tar",
])

alias(
    name = "pnpm",
    actual = "bin/pnpm{exe}",
)
""".format(exe = exe),
        executable = False,
    )

_arcane_pnpm_store_repo = repository_rule(
    implementation = _arcane_pnpm_store_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    },
)

def _arcane_go_modcache_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    arcane = ws_root.get_child("3rdparty/arcane")
    is_win = "win" in rctx.os.name.lower()
    exe = ".exe" if is_win else ""
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("python3 is required to pack arcane offline Go module cache")

    go_root = rctx.path(rctx.attr._go_root).dirname
    go_bin = go_root.get_child("bin/go" + exe)

    for rel in (
        "backend/go.mod",
        "backend/go.sum",
        "cli/go.mod",
        "cli/go.sum",
        "types/go.mod",
        "types/go.sum",
    ):
        src = arcane.get_child(rel)
        rctx.watch(src)
        rctx.file("_work/" + rel, rctx.read(src), executable = False)

    modcache_dir = rctx.path("_modcache")
    gopath_dir = rctx.path("_gopath")
    gocache_dir = rctx.path("_gocache")
    rctx.file("_gopath/.keep", "", executable = False)
    rctx.file("_gocache/.keep", "", executable = False)

    host_proxy = rctx.os.environ.get("GOPROXY", "")
    goproxy = (host_proxy + ",https://proxy.golang.org,direct") if host_proxy else "https://proxy.golang.org,direct"
    go_env = {
        "GOROOT": str(go_root),
        "GOPATH": str(gopath_dir),
        "GOMODCACHE": str(modcache_dir),
        "GOCACHE": str(gocache_dir),
        "GOENV": "NUL" if is_win else "/dev/null",
        "GOPROXY": goproxy,
        "GOSUMDB": "sum.golang.org",
        "GOWORK": "off",
        "GOFLAGS": "-modcacherw",
        "GOTOOLCHAIN": "local",
        "CGO_ENABLED": "0",
    }

    res = None
    for _ in range(3):
        res = rctx.execute(
            [str(go_bin), "mod", "download"],
            working_directory = "_work/backend",
            environment = go_env,
            timeout = 600,
        )
        if res.return_code == 0:
            break
    if res.return_code != 0:
        fail("arcane go mod download failed:\n{}\n{}".format(res.stdout, res.stderr))

    _pack_tar(rctx, python, modcache_dir, rctx.path("gomodcache.tar"))
    rctx.delete("_work")
    rctx.delete("_modcache")
    rctx.delete("_gopath")
    rctx.delete("_gocache")

    rctx.file(
        "BUILD.bazel",
        'package(default_visibility = ["//visibility:public"])\nexports_files(["gomodcache.tar"])\n',
        executable = False,
    )

_arcane_go_modcache_repo = repository_rule(
    implementation = _arcane_go_modcache_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_go_root": attr.label(default = Label("@go_sdk//:ROOT")),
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

def _gfxstream_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    gfx = ws_root.get_child("3rdparty/gfxstream")

    skip_top = {
        ".git": True,
        ".bazelrc": True,
        "BUILD.bazel": True,
        "MODULE.bazel": True,
        "REPO.bazel": True,
        "third_party": True,
    }
    for entry in gfx.readdir():
        if entry.basename in skip_top:
            continue
        rctx.symlink(entry, entry.basename)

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
            "BUILD.mesa.bazel": (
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
                    "@mobileglues_src//:glslangValidator",
                ),
            ),
            "BUILD.drm.bazel": (
                (
                    '"python3 $(location :',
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
                elif name == "mesa" and sub_name == "BUILD.mesa.bazel":
                    append_text = """
exports_files(["meson.build"], visibility = ["//visibility:public"])

filegroup(
    name = "winsys_window_hdrs",
    srcs = glob([
        "include/**",
        "src/**/*.h",
        "src/**/*.hpp",
    ]),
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

def _mobileglues_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    mg = ws_root.get_child("3rdparty/mobileglues")
    rctx.symlink(mg.get_child("LICENSE"), "LICENSE")
    rctx.symlink(mg.get_child("MobileGlues-cpp"), "MobileGlues-cpp")
    rctx.symlink(rctx.path(rctx.attr._build_file), "BUILD.bazel")

_mobileglues_repo = repository_rule(
    implementation = _mobileglues_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_build_file": attr.label(default = Label("//bazel/overlays:mobileglues.BUILD.bazel")),
    },
)

def _box64_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    box64 = ws_root.get_child("3rdparty/box64")
    for entry in ("LICENSE", "CMakeLists.txt", "rebuild_wrappers.py", "src", "system", "tools"):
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
    _gvisor_sandbox_options_repo(name = "gvisor_sandbox_options")
    _arcane_src_repo(name = "arcane_src")
    _arcane_pnpm_store_repo(name = "arcane_pnpm_store")
    _arcane_go_modcache_repo(name = "arcane_go_modcache")
    _gfxstream_repo(name = "gfxstream")
    _mobileglues_repo(name = "mobileglues_src")
    _box64_repo(name = "box64_src")
    return mctx.extension_metadata(reproducible = True)

submodules = module_extension(
    implementation = _submodules_ext_impl,
)
