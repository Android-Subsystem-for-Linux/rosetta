"""Generic offline per-package pnpm dependency archives for reproducible Node.js builds."""

_PNPM_PLATFORMS = (
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-x64",
    "win32-arm64",
    "win32-x64",
)

def _pnpm_toolchain_impl(ctx):
    package_deps = {
        pkg_rel: target.files.to_list()[0]
        for target, pkg_rel in ctx.attr.deps_tars.items()
    }
    return [platform_common.ToolchainInfo(package_deps = package_deps)]

pnpm_toolchain = rule(
    implementation = _pnpm_toolchain_impl,
    attrs = {
        "deps_tars": attr.label_keyed_string_dict(mandatory = True, allow_files = True),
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
    script = rctx.path(rctx.attr._pack_tar_script)
    rctx.watch(script)
    res = rctx.execute([python, str(script), str(src_dir), str(out_tar)] + list(exclude_dirs))
    if res.return_code != 0:
        fail("failed to pack {} into {}: {}".format(src_dir, out_tar, res.stderr))

def _download_pnpm(rctx, platform):
    url = "https://registry.npmjs.org/@pnpm/exe.{p}/-/exe.{p}-{v}.tgz".format(
        p = platform,
        v = rctx.attr.version,
    )
    rctx.download_and_extract(url = url, integrity = rctx.attr.integrities[platform], output = platform)
    return platform + "/package/pnpm" + (".exe" if platform.startswith("win32-") else "")

def _pkg_slug(pkg_rel):
    return pkg_rel.replace("/", "_").replace("-", "_")

def _write_workspace_skeleton(rctx, root, workspace_files, workspace_yaml):
    for rel, content in workspace_files:
        rctx.file(root + "/" + rel, content, executable = False)
    rctx.file(root + "/pnpm-workspace.yaml", workspace_yaml, executable = False)

def _pnpm_store_repo_impl(rctx):
    host = _host_pnpm_key(rctx)
    platform = rctx.attr.platform
    target_os, target_cpu = platform.split("-")
    pnpm_host = rctx.path(_download_pnpm(rctx, host))
    python = rctx.which("python3") or rctx.which("python")
    if not python:
        fail("Python is required to pack offline pnpm dependency archives")

    pkg_src = rctx.path(rctx.attr.package_json)
    lock_src = rctx.path(rctx.attr.lockfile)
    rctx.watch(pkg_src)
    rctx.watch(lock_src)
    workspace_files = [
        ("package.json", rctx.read(pkg_src)),
        ("pnpm-lock.yaml", rctx.read(lock_src)),
    ]
    pkg_rels = []
    for pkg_label in rctx.attr.workspace_packages:
        wp_src = rctx.path(pkg_label)
        rctx.watch(wp_src)
        rel = (pkg_label.package + "/" if pkg_label.package else "") + pkg_label.name
        workspace_files.append((rel, rctx.read(wp_src)))
        pkg_rels.append(pkg_label.package)

    workspace_content = ""
    if rctx.attr.workspace:
        ws_src = rctx.path(rctx.attr.workspace)
        rctx.watch(ws_src)
        workspace_content = rctx.read(ws_src).rstrip("\n")
    workspace_lines = [workspace_content] if workspace_content else []
    if "ignoreScripts:" not in workspace_content:
        workspace_lines.append("ignoreScripts: true")
    if platform != host:
        workspace_lines.extend([
            "supportedArchitectures:",
            "  os: [{}]".format(target_os),
            "  cpu: [{}]".format(target_cpu),
        ])
        if target_os == "linux":
            workspace_lines.append("  libc: [glibc]")
    workspace_yaml = "\n".join(workspace_lines) + "\n"

    _write_workspace_skeleton(rctx, "_work", workspace_files, workspace_yaml)

    store_dir = rctx.path("_store")
    home_dir = rctx.path("_home")
    rctx.file("_home/.keep", "", executable = False)
    base_env = {
        "HOME": str(home_dir),
        "CI": "true",
        "PNPM_MANAGE_PACKAGE_MANAGER_VERSIONS": "false",
    }
    res = rctx.execute(
        [
            str(pnpm_host),
            "fetch",
            "--frozen-lockfile",
            "--store-dir",
            str(store_dir),
        ],
        working_directory = "_work",
        environment = base_env,
        timeout = 600,
    )
    if res.return_code != 0:
        fail("pnpm fetch failed:\n{}\n{}".format(res.stdout, res.stderr))

    # Materialize isolated node_modules per workspace package so actions extract only their own
    # resolved dependencies without downloading the pnpm binary or full monorepo store.
    deps_tars = {}
    for pkg_rel in sorted(pkg_rels):
        slug = _pkg_slug(pkg_rel)
        inst_dir = "_inst_" + slug
        tar_name = "deps_{}.tar".format(slug)
        _write_workspace_skeleton(rctx, inst_dir, workspace_files, workspace_yaml)
        install_res = rctx.execute(
            [
                str(pnpm_host),
                "install",
                "--offline",
                "--frozen-lockfile",
                "--trust-lockfile",
                "--filter",
                "{{{}}}...".format(pkg_rel),
                "--store-dir",
                str(store_dir),
            ],
            working_directory = inst_dir,
            environment = base_env,
            timeout = 600,
        )
        if install_res.return_code != 0:
            fail("pnpm install failed for {}:\n{}\n{}".format(pkg_rel, install_res.stdout, install_res.stderr))
        for volatile_file in (
            inst_dir + "/node_modules/.modules.yaml",
            inst_dir + "/node_modules/.pnpm-workspace-state-v1.json",
        ):
            rctx.delete(volatile_file)
        _pack_tar(
            rctx,
            python,
            rctx.path(inst_dir),
            rctx.path(tar_name),
        )
        rctx.delete(inst_dir)
        deps_tars[tar_name] = pkg_rel

    rctx.delete(host)
    rctx.delete("_work")
    rctx.delete("_store")
    rctx.delete("_home")
    rctx.file(
        "BUILD.bazel",
        """load("{defs}", "pnpm_toolchain")

pnpm_toolchain(
    name = "toolchain_impl",
    deps_tars = {deps_tars},
    visibility = ["//visibility:public"],
)
""".format(
            defs = str(Label("//bazel/rules:pnpm.bzl")),
            deps_tars = json.encode_indent(deps_tars, indent = "    "),
        ),
    )

_pnpm_store_repo = repository_rule(
    implementation = _pnpm_store_repo_impl,
    attrs = {
        "version": attr.string(mandatory = True),
        "platform": attr.string(mandatory = True),
        "integrities": attr.string_dict(mandatory = True),
        "package_json": attr.label(mandatory = True),
        "lockfile": attr.label(mandatory = True),
        "workspace": attr.label(default = None),
        "workspace_packages": attr.label_list(default = []),
        "_pack_tar_script": attr.label(default = Label("//bazel/rules:pack_tar.py")),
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
                    workspace = tag.workspace,
                    workspace_packages = tag.workspace_packages,
                )
    return mctx.extension_metadata(reproducible = True, facts = facts)

pnpm = module_extension(
    implementation = _pnpm_impl,
    tag_classes = {
        "store": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "package_json": attr.label(mandatory = True),
            "lockfile": attr.label(mandatory = True),
            "workspace": attr.label(default = None),
            "workspace_packages": attr.label_list(default = []),
        }),
    },
)
