"""Bzlmod extension resolving workspace uv.lock wheels offline for cosmo-python (pure) and host CPython (native)."""

load(
    ":uv_lock_parser.bzl",
    "HOST_PLATFORMS",
    "collect_closure",
    "normalize_pkg_name",
    "parse_uv_lock",
    "resolve_pkg_id",
    "try_pick_platform_wheel",
    "try_pick_pure_python_wheel",
)

def _extract_wheels_to_repo(rctx, urls, sha256s, filenames):
    build_lines = [
        'package(default_visibility = ["//visibility:public"])',
        "",
    ]
    for norm_name in sorted(urls.keys()):
        url = urls[norm_name]
        sha256 = sha256s[norm_name]
        filename = filenames[norm_name]
        whl_rel = "_wheels/" + filename
        pkg_dir = "pkgs/" + norm_name
        rctx.download(
            url = url,
            sha256 = sha256,
            output = whl_rel,
        )
        rctx.extract(
            archive = whl_rel,
            output = pkg_dir,
            type = "zip",
        )
        rctx.delete(whl_rel)
        rctx.file(pkg_dir + "/.root", norm_name + "\n", executable = False)
        build_lines.extend([
            "filegroup(",
            '    name = "{}",'.format(norm_name),
            '    srcs = glob(["{}/**"], exclude_directories = 1),'.format(pkg_dir),
            ")",
            "",
            "filegroup(",
            '    name = "{}_root",'.format(norm_name),
            '    srcs = ["{}/.root"],'.format(pkg_dir),
            ")",
            "",
        ])
    rctx.delete("_wheels")
    return build_lines

def _uv_platform_wheels_repo_impl(rctx):
    build_lines = _extract_wheels_to_repo(rctx, rctx.attr.urls, rctx.attr.sha256s, rctx.attr.filenames)
    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)

_uv_platform_wheels_repo = repository_rule(
    implementation = _uv_platform_wheels_repo_impl,
    attrs = {
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
    },
)

def _append_platform_package_targets(build_lines, hub_name, platform_pkgs):
    for plat_key, os_c, cpu_c in HOST_PLATFORMS:
        build_lines.extend([
            "config_setting(",
            '    name = "_plat_{}",'.format(plat_key),
            "    constraint_values = [",
            '        "{}",'.format(os_c),
            '        "{}",'.format(cpu_c),
            "    ],",
            ")",
            "",
        ])

    for pkg_name in sorted(platform_pkgs):
        build_lines.extend([
            "filegroup(",
            '    name = "{}",'.format(pkg_name),
            "    srcs = select({",
        ])
        for plat_key, _, _ in HOST_PLATFORMS:
            build_lines.append(
                '        ":_plat_{plat}": ["@{repo}_{plat}//:{pkg}"],'.format(
                    plat = plat_key,
                    repo = hub_name,
                    pkg = pkg_name,
                ),
            )
        build_lines.extend([
            "    }),",
            ")",
            "",
            "filegroup(",
            '    name = "{}_root",'.format(pkg_name),
            "    srcs = select({",
        ])
        for plat_key, _, _ in HOST_PLATFORMS:
            build_lines.append(
                '        ":_plat_{plat}": ["@{repo}_{plat}//:{pkg}_root"],'.format(
                    plat = plat_key,
                    repo = hub_name,
                    pkg = pkg_name,
                ),
            )
        build_lines.extend([
            "    }),",
            ")",
            "",
        ])

def _uv_wheels_repo_impl(rctx):
    build_lines = _extract_wheels_to_repo(rctx, rctx.attr.urls, rctx.attr.sha256s, rctx.attr.filenames)

    if rctx.attr.platform_packages:
        _append_platform_package_targets(build_lines, rctx.attr.hub_name, rctx.attr.platform_packages)

    for group_name in sorted(rctx.attr.groups.keys()):
        pkg_names = rctx.attr.groups[group_name]
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}",'.format(group_name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        ":{}",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")
        build_lines.append("filegroup(")
        build_lines.append('    name = "{}_roots",'.format(group_name))
        build_lines.append("    srcs = [")
        for p in pkg_names:
            build_lines.append('        ":{}_root",'.format(p))
        build_lines.append("    ],")
        build_lines.append(")")
        build_lines.append("")

    rctx.file("BUILD.bazel", "\n".join(build_lines), executable = False)

_uv_wheels_repo = repository_rule(
    implementation = _uv_wheels_repo_impl,
    attrs = {
        "hub_name": attr.string(mandatory = True),
        "urls": attr.string_dict(mandatory = True),
        "sha256s": attr.string_dict(mandatory = True),
        "filenames": attr.string_dict(mandatory = True),
        "platform_packages": attr.string_list(default = []),
        "groups": attr.string_list_dict(mandatory = True),
    },
)

def _collect_tag_groups(tag, packages, by_name, lock_label):
    pure_members = {normalize_pkg_name(m): True for m in tag.pure_python_members}
    pure_dev_groups = {normalize_pkg_name(g): True for g in tag.pure_python_dev_groups}
    groups = {}
    all_ids = {}
    must_be_pure = {}

    for member in tag.members:
        norm_member = normalize_pkg_name(member)
        member_id = resolve_pkg_id(packages, by_name, norm_member, "", lock_label)
        member_pkg = packages[member_id]
        closure_ids = collect_closure(
            packages,
            by_name,
            member_pkg["dependencies"],
            [member_id],
            lock_label,
        )
        groups[norm_member + "_runtime"] = sorted([k for k, _ in closure_ids])
        for pkg_id in closure_ids:
            all_ids[pkg_id] = True
            if norm_member in pure_members:
                must_be_pure[pkg_id[0]] = True

    if tag.dev_package:
        dev_key = normalize_pkg_name(tag.dev_package)
        dev_id = resolve_pkg_id(packages, by_name, dev_key, "", lock_label)
        dev_pkg = packages[dev_id]
        all_dev_ids = {}
        for grp_name in sorted(dev_pkg["dev_dependencies"].keys()):
            grp_ids = collect_closure(
                packages,
                by_name,
                dev_pkg["dev_dependencies"][grp_name],
                [dev_id],
                lock_label,
            )
            target_name = "dev" if grp_name == "dev" else "dev_" + grp_name
            groups[target_name] = sorted([k for k, _ in grp_ids])
            for pkg_id in grp_ids:
                all_ids[pkg_id] = True
                all_dev_ids[pkg_id] = True
                if grp_name in pure_dev_groups:
                    must_be_pure[pkg_id[0]] = True
        if "dev" not in groups:
            groups["dev"] = sorted([k for k, _ in all_dev_ids.keys()])
    else:
        groups["dev"] = []

    return groups, all_ids, must_be_pure

def _partition_tag_wheels(tag, packages, all_ids, must_be_pure, lock_label):
    pure_urls = {}
    pure_sha256s = {}
    pure_filenames = {}
    plat_urls = {plat_key: {} for plat_key, _, _ in HOST_PLATFORMS}
    plat_sha256s = {plat_key: {} for plat_key, _, _ in HOST_PLATFORMS}
    plat_filenames = {plat_key: {} for plat_key, _, _ in HOST_PLATFORMS}
    platform_packages = []

    selected_versions = {}
    for pkg_id in sorted(all_ids.keys()):
        pkg_key, pkg_ver = pkg_id
        if pkg_key in selected_versions and selected_versions[pkg_key] != pkg_ver:
            fail("{}: conflicting versions for '{}' in closure: '{}' and '{}'".format(
                lock_label,
                pkg_key,
                selected_versions[pkg_key],
                pkg_ver,
            ))
        selected_versions[pkg_key] = pkg_ver
        pkg = packages[pkg_id]
        pure_whl = try_pick_pure_python_wheel(pkg, lock_label)

        if pkg_key in must_be_pure:
            if pure_whl == None:
                fail("{}: cosmo-python package '{}' has no pure-Python py3-none-any.whl wheel".format(
                    lock_label,
                    pkg["name"],
                ))
            pure_urls[pkg_key], pure_sha256s[pkg_key], pure_filenames[pkg_key] = pure_whl
            continue

        # Host-only package: prefer compiled platform wheel matching python_abi when available
        # (required for C extensions such as librt/ast-serialize, and accelerates mypyc mypy).
        has_native = False
        per_plat = {}
        if tag.python_abi:
            for plat_key, _, _ in HOST_PLATFORMS:
                native_whl = try_pick_platform_wheel(pkg, plat_key, tag.python_abi, lock_label)
                if native_whl != None:
                    has_native = True
                    per_plat[plat_key] = native_whl
                elif pure_whl != None:
                    per_plat[plat_key] = pure_whl
        if has_native:
            missing = [p for p, _, _ in HOST_PLATFORMS if p not in per_plat]
            if missing:
                fail("{}: host package '{}' lacks {} wheels for platforms: {}".format(
                    lock_label,
                    pkg["name"],
                    tag.python_abi,
                    ", ".join(missing),
                ))
            platform_packages.append(pkg_key)
            for plat_key, whl in per_plat.items():
                plat_urls[plat_key][pkg_key], plat_sha256s[plat_key][pkg_key], plat_filenames[plat_key][pkg_key] = whl
        elif pure_whl != None:
            pure_urls[pkg_key], pure_sha256s[pkg_key], pure_filenames[pkg_key] = pure_whl
        else:
            fail("{}: package '{}' has neither pure-Python nor {} platform wheels".format(
                lock_label,
                pkg["name"],
                tag.python_abi,
            ))

    return struct(
        pure_urls = pure_urls,
        pure_sha256s = pure_sha256s,
        pure_filenames = pure_filenames,
        plat_urls = plat_urls,
        plat_sha256s = plat_sha256s,
        plat_filenames = plat_filenames,
        platform_packages = platform_packages,
    )

def _uv_lock_impl(mctx):
    for mod in mctx.modules:
        if not mod.is_root:
            continue
        for tag in mod.tags.from_file:
            content = mctx.read(tag.lock)
            lock_label = str(tag.lock)
            packages, by_name = parse_uv_lock(content, lock_label)
            groups, all_ids, must_be_pure = _collect_tag_groups(tag, packages, by_name, lock_label)
            wheels = _partition_tag_wheels(tag, packages, all_ids, must_be_pure, lock_label)
            groups["all"] = sorted(list(wheels.pure_urls.keys()) + wheels.platform_packages)

            for plat_key, _, _ in HOST_PLATFORMS:
                if wheels.platform_packages:
                    _uv_platform_wheels_repo(
                        name = "{}_{}".format(tag.name, plat_key),
                        urls = wheels.plat_urls[plat_key],
                        sha256s = wheels.plat_sha256s[plat_key],
                        filenames = wheels.plat_filenames[plat_key],
                    )

            _uv_wheels_repo(
                name = tag.name,
                hub_name = tag.name,
                urls = wheels.pure_urls,
                sha256s = wheels.pure_sha256s,
                filenames = wheels.pure_filenames,
                platform_packages = sorted(wheels.platform_packages),
                groups = groups,
            )
    return mctx.extension_metadata(reproducible = True)

uv_lock = module_extension(
    implementation = _uv_lock_impl,
    tag_classes = {
        "from_file": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "lock": attr.label(mandatory = True, allow_single_file = True),
            "dev_package": attr.string(default = ""),
            "members": attr.string_list(mandatory = True),
            "pure_python_members": attr.string_list(default = []),
            "pure_python_dev_groups": attr.string_list(default = []),
            "python_abi": attr.string(default = ""),
        }),
    },
)
