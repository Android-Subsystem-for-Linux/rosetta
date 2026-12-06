"""Bzlmod extension mounting read-only 3rdparty submodules and arcane offline dependency caches."""

_PNPM_PLATFORMS = (
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-x64",
    "win32-arm64",
    "win32-x64",
)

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
    # Deterministic PAX archive (sorted relative paths, zeroed uid/gid/mtime/owner, normalized modes)
    # so macOS, Windows, Linux, and CI produce identical digests and share RBE cache globally.
    script = """import os, stat, sys, tarfile
src_dir, out_tar = sys.argv[1], sys.argv[2]
excludes = set(sys.argv[3:])
entries = []
for root, dirs, files in os.walk(src_dir):
    dirs[:] = sorted(d for d in dirs if d not in excludes)
    rel_root = os.path.relpath(root, src_dir).replace(os.sep, "/")
    if rel_root != ".":
        entries.append((rel_root, root, True))
    for name in sorted(files):
        full = os.path.join(root, name)
        rel = name if rel_root == "." else rel_root + "/" + name
        entries.append((rel, full, False))
with tarfile.open(out_tar, "w", format=tarfile.PAX_FORMAT) as tf:
    for rel, full, is_dir in entries:
        st = os.lstat(full)
        ti = tarfile.TarInfo(name=rel)
        ti.mtime = 0
        ti.uid = 0
        ti.gid = 0
        ti.uname = ""
        ti.gname = ""
        if stat.S_ISLNK(st.st_mode):
            ti.type = tarfile.SYMTYPE
            ti.linkname = os.readlink(full)
            ti.mode = 0o777
            tf.addfile(ti)
        elif is_dir:
            ti.type = tarfile.DIRTYPE
            ti.mode = 0o755
            tf.addfile(ti)
        else:
            ti.type = tarfile.REGTYPE
            ti.size = st.st_size
            ti.mode = 0o755 if (st.st_mode & 0o111) else 0o644
            with open(full, "rb") as f:
                tf.addfile(ti, f)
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
    version = rctx.attr.pnpm_version
    url = "https://registry.npmjs.org/@pnpm/exe.{p}/-/exe.{p}-{v}.tgz".format(p = key, v = version)
    integrity = rctx.attr.pnpm_integrities[key]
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
        content = rctx.read(src)
        if rel == "pnpm-workspace.yaml":
            extra = ["", "ignoreScripts: true"]
            if rctx.attr.target_os:
                extra.extend([
                    "supportedArchitectures:",
                    "  os: [{}]".format(rctx.attr.target_os),
                    "  cpu: [{}]".format(rctx.attr.target_cpu),
                ])
                if rctx.attr.target_libc:
                    extra.append("  libc: [{}]".format(rctx.attr.target_libc))
            content = content + "\n".join(extra) + "\n"
        rctx.file("_work/" + rel, content, executable = False)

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
        """load("{toolchain_bzl}", "binary_toolchain")

package(default_visibility = ["//visibility:public"])

exports_files([
    "bin/pnpm{exe}",
    "store.tar",
])

alias(
    name = "pnpm",
    actual = "bin/pnpm{exe}",
)

binary_toolchain(
    name = "store_toolchain",
    binary = "store.tar",
)
""".format(
            toolchain_bzl = str(rctx.attr._toolchain_bzl),
            exe = exe,
        ),
        executable = False,
    )

_arcane_pnpm_store_repo = repository_rule(
    implementation = _arcane_pnpm_store_impl,
    attrs = {
        "pnpm_version": attr.string(mandatory = True),
        "pnpm_integrities": attr.string_dict(mandatory = True),
        "target_os": attr.string(default = ""),
        "target_cpu": attr.string(default = ""),
        "target_libc": attr.string(default = ""),
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
    },
)

def _pnpm_bin_impl(rctx):
    platform = rctx.attr.platform
    exe = ".exe" if platform.startswith("win32-") else ""
    url = "https://registry.npmjs.org/@pnpm/exe.{p}/-/exe.{p}-{v}.tgz".format(
        p = platform,
        v = rctx.attr.version,
    )
    rctx.download_and_extract(
        url = url,
        integrity = rctx.attr.integrity,
    )
    rctx.file(
        "BUILD.bazel",
        content = """load("{toolchain_bzl}", "binary_toolchain")

package(default_visibility = ["//visibility:public"])

exports_files(["package/pnpm{exe}"])

binary_toolchain(
    name = "toolchain_impl",
    binary = "package/pnpm{exe}",
)
""".format(
            toolchain_bzl = str(rctx.attr._toolchain_bzl),
            exe = exe,
        ),
        executable = False,
    )

_pnpm_bin_repo = repository_rule(
    implementation = _pnpm_bin_impl,
    attrs = {
        "platform": attr.string(mandatory = True),
        "version": attr.string(mandatory = True),
        "integrity": attr.string(mandatory = True),
        "_toolchain_bzl": attr.label(default = Label("//bazel/rules:binary_toolchain.bzl")),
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
    # Use '|' so transient mirror errors (EOF/5xx/timeout) fall back to proxy.golang.org.
    goproxy = (host_proxy + "|https://proxy.golang.org,direct") if host_proxy else "https://proxy.golang.org,direct"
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

def _collect_patch_targets(rctx, patch_labels):
    """Collects relative paths modified by unified diff patches (`+++ b/<path>`)."""
    targets = {}
    for lbl in patch_labels:
        p = rctx.path(lbl)
        rctx.watch(p)
        for line in rctx.read(p).splitlines():
            if line.startswith("+++ b/"):
                rel = line[len("+++ b/"):].split("\t")[0].strip()
                if rel and rel != "/dev/null":
                    targets[rel] = True
    return targets

def _materialize_subtree(rctx, src_dir, dst_prefix, targets):
    """Symlinks untouched entries under `src_dir` and copies only leaf files listed in `targets`."""
    queue = [(src_dir, dst_prefix)]
    for _ in range(64):
        if not queue:
            break
        cur_src, cur_prefix = queue.pop(0)
        prefix_slash = cur_prefix + "/"
        for entry in cur_src.readdir():
            rel = prefix_slash + entry.basename
            if rel in targets:
                rctx.watch(entry)
                rctx.file(rel, rctx.read(entry), executable = False)
                continue
            rel_dir = rel + "/"
            if any([t.startswith(rel_dir) for t in targets]):
                queue.append((entry, rel))
            else:
                rctx.symlink(entry, rel)

def _gfxstream_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    gfx = ws_root.get_child("3rdparty/gfxstream")

    skip_top = {
        ".git": True,
        ".bazelrc": True,
        "BUILD.bazel": True,
        "MODULE.bazel": True,
        "REPO.bazel": True,
        "host": True,
        "third_party": True,
    }
    for entry in gfx.readdir():
        if entry.basename in skip_top:
            continue
        rctx.symlink(entry, entry.basename)

    # Materialize every host file touched by Android patches so the read-only
    # 3rdparty/gfxstream submodule stays strictly untouched when rctx.patch runs.
    patch_targets = _collect_patch_targets(
        rctx,
        [rctx.attr._android_native_window_patch, rctx.attr._android_vulkan_patch],
    )
    _materialize_subtree(rctx, gfx.get_child("host"), "host", patch_targets)
    rctx.patch(rctx.attr._android_native_window_patch, strip = 1)
    rctx.patch(rctx.attr._android_vulkan_patch, strip = 1)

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
                (
                    'load("@rules_cc//cc:cc_binary.bzl", "cc_binary")',
                    'load("@rules_bison//bison:bison.bzl", "bison")\nload("@rules_cc//cc:cc_binary.bzl", "cc_binary")\nload("@rules_cc//cc:cc_import.bzl", "cc_import")\nload("@rules_flex//flex:flex.bzl", "flex")',
                ),
                (
                    '"VK_USE_PLATFORM_DISPLAY_KHR",',
                    '"VK_USE_PLATFORM_DISPLAY_KHR",\n        "VK_USE_PLATFORM_WAYLAND_KHR",\n        "VK_USE_PLATFORM_XCB_KHR",\n        "VK_USE_PLATFORM_XLIB_KHR",',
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
                    frag_path = rctx.path(rctx.attr._mesa_linux_vulkan_frag)
                    zink_frag_path = rctx.path(rctx.attr._mesa_linux_zink_frag)
                    rctx.watch(frag_path)
                    rctx.watch(zink_frag_path)
                    append_text = rctx.read(frag_path) + "\n" + rctx.read(zink_frag_path)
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
        "_android_native_window_patch": attr.label(
            default = Label("//bazel/overlays:gfxstream_android_native_window.patch"),
        ),
        "_android_vulkan_patch": attr.label(
            default = Label("//bazel/overlays:gfxstream_android_vulkan.patch"),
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

def _read_arcane_pnpm_version(mctx):
    ws_root = mctx.path(Label("//:MODULE.bazel")).dirname
    pkg_json = json.decode(mctx.read(ws_root.get_child("3rdparty/arcane/package.json")))
    pm = pkg_json.get("packageManager", "")
    if not pm.startswith("pnpm@"):
        fail("3rdparty/arcane/package.json must declare packageManager 'pnpm@<version>', got: " + pm)
    return pm[len("pnpm@"):].split("+")[0]

def _fetch_pnpm_integrities(mctx, version):
    integrities = {}
    for platform in _PNPM_PLATFORMS:
        url = "https://registry.npmjs.org/@pnpm/exe.{p}/{v}".format(p = platform, v = version)
        out = "_pnpm_exe_{p}.json".format(p = platform)
        mctx.download(url = url, output = out)
        meta = json.decode(mctx.read(out))
        integrity = meta.get("dist", {}).get("integrity")
        if not integrity:
            fail("Missing dist.integrity in " + url)
        integrities[platform] = integrity
    return integrities

def _submodules_ext_impl(mctx):
    pnpm_version = _read_arcane_pnpm_version(mctx)
    fact_key = "pnpm:" + pnpm_version
    pnpm_integrities = mctx.facts.get(fact_key)
    if not pnpm_integrities:
        pnpm_integrities = _fetch_pnpm_integrities(mctx, pnpm_version)

    _gvisor_sandbox_options_repo(name = "gvisor_sandbox_options")
    _arcane_src_repo(name = "arcane_src")
    _arcane_pnpm_store_repo(
        name = "arcane_pnpm_store",
        pnpm_version = pnpm_version,
        pnpm_integrities = pnpm_integrities,
    )
    _arcane_pnpm_store_repo(
        name = "arcane_pnpm_store_linux_x64",
        pnpm_version = pnpm_version,
        pnpm_integrities = pnpm_integrities,
        target_cpu = "x64",
        target_libc = "glibc",
        target_os = "linux",
    )
    for platform in _PNPM_PLATFORMS:
        _pnpm_bin_repo(
            name = "pnpm_" + platform.replace("-", "_"),
            platform = platform,
            version = pnpm_version,
            integrity = pnpm_integrities[platform],
        )
    _arcane_go_modcache_repo(name = "arcane_go_modcache")
    _gfxstream_repo(name = "gfxstream")
    _mobileglues_repo(name = "mobileglues_src")
    _box64_repo(name = "box64_src")
    return mctx.extension_metadata(
        reproducible = True,
        facts = {fact_key: pnpm_integrities},
    )

submodules = module_extension(
    implementation = _submodules_ext_impl,
)
