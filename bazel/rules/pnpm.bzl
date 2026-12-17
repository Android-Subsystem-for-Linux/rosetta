"""Generic offline pnpm store and toolchain rules for reproducible Node.js builds."""

_PNPM_PLATFORMS = (
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-x64",
    "win32-arm64",
    "win32-x64",
)

def _pnpm_toolchain_impl(ctx):
    return [platform_common.ToolchainInfo(binary = ctx.file.binary, store = ctx.file.store)]

pnpm_toolchain = rule(
    implementation = _pnpm_toolchain_impl,
    attrs = {
        "binary": attr.label(mandatory = True, allow_single_file = True),
        "store": attr.label(mandatory = True, allow_single_file = True),
    },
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

def _download_pnpm(rctx, platform):
    url = "https://registry.npmjs.org/@pnpm/exe.{p}/-/exe.{p}-{v}.tgz".format(
        p = platform,
        v = rctx.attr.version,
    )
    rctx.download_and_extract(url = url, integrity = rctx.attr.integrities[platform], output = platform)
    return platform + "/package/pnpm" + (".exe" if platform.startswith("win32-") else "")

def _pnpm_store_repo_impl(rctx):
    host = _host_pnpm_key(rctx)
    platform = rctx.attr.platform
    target_os, target_cpu = platform.split("-")
    binary = _download_pnpm(rctx, platform)
    pnpm_host = rctx.path(binary if host == platform else _download_pnpm(rctx, host))
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("Python is required to pack the offline pnpm store")

    pkg_src = rctx.path(rctx.attr.package_json)
    lock_src = rctx.path(rctx.attr.lockfile)
    rctx.watch(pkg_src)
    rctx.watch(lock_src)
    rctx.file("_work/package.json", rctx.read(pkg_src), executable = False)
    rctx.file("_work/pnpm-lock.yaml", rctx.read(lock_src), executable = False)

    workspace_lines = ["ignoreScripts: true"]
    if platform != host:
        workspace_lines.extend([
            "supportedArchitectures:",
            "  os: [{}]".format(target_os),
            "  cpu: [{}]".format(target_cpu),
        ])
        if target_os == "linux":
            workspace_lines.append("  libc: [glibc]")
    rctx.file("_work/pnpm-workspace.yaml", "\n".join(workspace_lines) + "\n", executable = False)

    store_dir = rctx.path("_store")
    home_dir = rctx.path("_home")
    rctx.file("_home/.keep", "", executable = False)
    res = rctx.execute(
        [
            str(pnpm_host),
            "fetch",
            "--frozen-lockfile",
            "--store-dir",
            str(store_dir),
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
        fail("pnpm fetch failed:\n{}\n{}".format(res.stdout, res.stderr))

    _pack_tar(rctx, python, store_dir, rctx.path("store.tar"), exclude_dirs = ("dir-clone-cache",))
    if host != platform:
        rctx.delete(host)
    rctx.delete("_work")
    rctx.delete("_store")
    rctx.delete("_home")
    rctx.file(
        "BUILD.bazel",
        """load("{defs}", "pnpm_toolchain")

pnpm_toolchain(
    name = "toolchain_impl",
    binary = "{binary}",
    store = "store.tar",
    visibility = ["//visibility:public"],
)
""".format(defs = str(Label("//bazel/rules:pnpm.bzl")), binary = binary),
    )

_pnpm_store_repo = repository_rule(
    implementation = _pnpm_store_repo_impl,
    attrs = {
        "version": attr.string(mandatory = True),
        "platform": attr.string(mandatory = True),
        "integrities": attr.string_dict(mandatory = True),
        "package_json": attr.label(mandatory = True),
        "lockfile": attr.label(mandatory = True),
    },
)

def _fetch_pnpm_integrities(mctx, version):
    integrities = {}
    for platform in _PNPM_PLATFORMS:
        url = "https://registry.npmjs.org/@pnpm/exe.{p}/{v}".format(p = platform, v = version)
        out = "_pnpm_exe_{v}_{p}.json".format(v = version.replace(".", "_"), p = platform)
        mctx.download(url = url, output = out)
        meta = json.decode(mctx.read(out))
        integrity = meta.get("dist", {}).get("integrity")
        if not integrity:
            fail("Missing dist.integrity in " + url)
        integrities[platform] = integrity
    return integrities

def _pnpm_impl(mctx):
    facts = {}
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.store:
            package_manager = json.decode(mctx.read(tag.package_json)).get("packageManager", "")
            if not package_manager.startswith("pnpm@"):
                fail("Expected pnpm in packageManager of {}, got '{}'".format(tag.package_json, package_manager))
            version = package_manager[len("pnpm@"):].split("+")[0]
            key = "pnpm:" + version
            if key not in facts:
                facts[key] = mctx.facts.get(key) or _fetch_pnpm_integrities(mctx, version)
            integrities = facts[key]
            for platform in _PNPM_PLATFORMS:
                suffix = platform.replace("-", "_")
                _pnpm_store_repo(
                    name = "{}_{}".format(tag.name, suffix),
                    version = version,
                    platform = platform,
                    integrities = integrities,
                    package_json = tag.package_json,
                    lockfile = tag.lockfile,
                )
    return mctx.extension_metadata(reproducible = True, facts = facts)

pnpm = module_extension(
    implementation = _pnpm_impl,
    tag_classes = {
        "store": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "package_json": attr.label(mandatory = True),
            "lockfile": attr.label(mandatory = True),
        }),
    },
)
