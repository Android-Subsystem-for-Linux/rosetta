"""Generic Bazel Aspect exporting Kotlin/Android module metadata, srcjars, and compile JARs for IDE sync."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")

_IdeProjectInfo = provider(
    doc = "Transitive IDE projection descriptors, artifacts, and Maven coordinates.",
    fields = {
        "infos": "depset[File] of .ide-info.json descriptors.",
        "artifacts": "depset[File] of .srcjar and non-Maven compile-time .jar files needed by the IDE.",
        "maven_coords": "depset[str] of transitive Maven coordinates discovered from external deps.",
        "maven_repos": "depset[str] of transitive Maven repository URLs discovered from external deps.",
        "maven_jar_coords": "depset[str] of 'jar_path=maven_coord' mappings for external Maven deps.",
        "prebuilt_jars": "depset[str] of compile JAR paths from prebuilt or external-source targets.",
        "is_maven_import": "bool indicating this target is exported via Maven coordinates rather than a workspace module.",
        "is_prebuilt": "bool indicating this target supplies prebuilt or external-source JARs rather than workspace sources.",
    },
)

def _extract_res_dirs(files):
    res_dirs = []
    gen_res_dirs = []
    gen_res_files = []
    seen = {}
    seen_gen = {}
    for f in files:
        path = f.short_path if f.is_source else f.path
        parts = path.split("/")
        for idx in range(len(parts) - 2, -1, -1):
            if parts[idx] == "res":
                rel = "/".join(parts[:idx + 1])
                if f.is_source:
                    if rel not in seen:
                        seen[rel] = True
                        res_dirs.append(rel)
                else:
                    gen_res_files.append(f)
                    if rel not in seen_gen:
                        seen_gen[rel] = True
                        gen_res_dirs.append(rel)
                break
    return sorted(res_dirs), sorted(gen_res_dirs), gen_res_files

def _has_maven_coordinates_tag(ctx):
    if hasattr(ctx.rule.attr, "tags"):
        for tag in ctx.rule.attr.tags:
            if tag.startswith("maven_coordinates="):
                return True
    return False

def _collect_external_maven_info(target, ctx):
    ext_coords = []
    ext_repos = []
    ext_jar_coords = []
    for attr_name in ("deps", "exports"):
        if hasattr(ctx.rule.attr, attr_name):
            val = getattr(ctx.rule.attr, attr_name)
            items = val if type(val) == "list" else ([val] if val else [])
            for dep in items:
                if _IdeProjectInfo in dep:
                    info = dep[_IdeProjectInfo]
                    ext_coords.append(info.maven_coords)
                    ext_repos.append(info.maven_repos)
                    ext_jar_coords.append(info.maven_jar_coords)

    own_coords = []
    own_repos = []
    own_jar_coords = []
    if JavaInfo in target and hasattr(ctx.rule.attr, "tags"):
        for tag in ctx.rule.attr.tags:
            if tag.startswith("maven_coordinates="):
                own_coords.append(tag[len("maven_coordinates="):])
            elif tag.startswith("maven_repository="):
                own_repos.append(tag[len("maven_repository="):])
        if own_coords:
            coord = own_coords[0]
            ji = target[JavaInfo]
            for f in depset(transitive = [ji.compile_jars, ji.full_compile_jars]).to_list():
                own_jar_coords.append("%s=%s" % (f.path, coord))

    return [
        _IdeProjectInfo(
            infos = depset(),
            artifacts = depset(),
            maven_coords = depset(own_coords, transitive = ext_coords),
            maven_repos = depset(own_repos, transitive = ext_repos),
            maven_jar_coords = depset(own_jar_coords, transitive = ext_jar_coords),
            prebuilt_jars = depset(),
            is_maven_import = True,
            is_prebuilt = False,
        ),
    ]

def _ide_project_info_aspect_impl(target, ctx):
    if target.label.repo_name != "" or _has_maven_coordinates_tag(ctx):
        return _collect_external_maven_info(target, ctx)

    child_infos = []
    child_artifacts = []
    child_maven_coords = []
    child_maven_repos = []
    child_maven_jar_coords = []
    child_prebuilt_jars = []
    direct_workspace_deps = []
    for attr_name in ("deps", "exports", "associates", "transform_deps"):
        if hasattr(ctx.rule.attr, attr_name):
            val = getattr(ctx.rule.attr, attr_name)
            items = val if type(val) == "list" else ([val] if val else [])
            for dep in items:
                is_maven = False
                is_prebuilt_dep = False
                if _IdeProjectInfo in dep:
                    info = dep[_IdeProjectInfo]
                    is_maven = info.is_maven_import
                    is_prebuilt_dep = info.is_prebuilt
                    child_infos.append(info.infos)
                    child_artifacts.append(info.artifacts)
                    child_maven_coords.append(info.maven_coords)
                    child_maven_repos.append(info.maven_repos)
                    child_maven_jar_coords.append(info.maven_jar_coords)
                    child_prebuilt_jars.append(info.prebuilt_jars)
                if dep.label.repo_name == "" and not is_maven and not is_prebuilt_dep:
                    direct_workspace_deps.append(str(dep.label))

    all_maven_coords = depset(transitive = child_maven_coords)
    all_maven_repos = depset(transitive = child_maven_repos)
    all_maven_jar_coords = depset(transitive = child_maven_jar_coords)
    all_prebuilt_jars = depset(transitive = child_prebuilt_jars)

    if JavaInfo not in target:
        return [
            _IdeProjectInfo(
                infos = depset(transitive = child_infos),
                artifacts = depset(transitive = child_artifacts),
                maven_coords = all_maven_coords,
                maven_repos = all_maven_repos,
                maven_jar_coords = all_maven_jar_coords,
                prebuilt_jars = all_prebuilt_jars,
                is_maven_import = False,
                is_prebuilt = False,
            ),
            OutputGroupInfo(
                ide_info = depset(transitive = child_infos),
                ide_artifacts = depset(transitive = child_artifacts),
            ),
        ]

    src_files = []
    srcjar_files = []
    for attr_name in ("srcs", "srcjars"):
        if hasattr(ctx.rule.attr, attr_name):
            for t in getattr(ctx.rule.attr, attr_name):
                for f in t.files.to_list():
                    if f.path.endswith(".srcjar"):
                        srcjar_files.append(f)
                    elif (
                        f.is_source and
                        not f.short_path.startswith("../") and
                        (f.path.endswith(".kt") or f.path.endswith(".java"))
                    ):
                        src_files.append(f.short_path)

    manifest_path = ""
    if hasattr(ctx.rule.attr, "manifest") and ctx.rule.attr.manifest:
        mfiles = ctx.rule.attr.manifest.files.to_list()
        if mfiles and mfiles[0].is_source:
            manifest_path = mfiles[0].short_path

    res_dirs = []
    gen_res_dirs = []
    gen_res_files = []
    if hasattr(ctx.rule.attr, "resource_files"):
        rfiles = []
        for t in ctx.rule.attr.resource_files:
            rfiles.extend(t.files.to_list())
        res_dirs, gen_res_dirs, gen_res_files = _extract_res_dirs(rfiles)

    custom_package = ""
    if hasattr(ctx.rule.attr, "custom_package"):
        custom_package = ctx.rule.attr.custom_package

    plugins = []
    if hasattr(ctx.rule.attr, "plugins"):
        for p in ctx.rule.attr.plugins:
            plugins.append(str(p.label))

    java_info = target[JavaInfo]
    maven_jar_coord_map = {}
    for pair in all_maven_jar_coords.to_list():
        jar_path, _, coord = pair.partition("=")
        if jar_path and coord:
            maven_jar_coord_map[jar_path] = coord
    local_jar_files = [
        f
        for f in java_info.transitive_compile_time_jars.to_list()
        if f.path not in maven_jar_coord_map
    ]
    transitive_jars = sorted({f.path: True for f in local_jar_files}.keys())

    kind = ctx.rule.kind
    is_workspace_module_target = (
        bool(src_files) or
        bool(srcjar_files) or
        bool(res_dirs) or
        bool(gen_res_dirs) or
        bool(manifest_path) or
        kind in ("android_library", "hilt_transform", "hilt_feature_bridge")
    )
    if not is_workspace_module_target:
        own_prebuilt = [
            f.path
            for f in depset(transitive = [java_info.compile_jars, java_info.full_compile_jars]).to_list()
            if f.path not in maven_jar_coord_map
        ]
        prebuilt_artifacts = depset(local_jar_files, transitive = child_artifacts)
        return [
            _IdeProjectInfo(
                infos = depset(transitive = child_infos),
                artifacts = prebuilt_artifacts,
                maven_coords = all_maven_coords,
                maven_repos = all_maven_repos,
                maven_jar_coords = all_maven_jar_coords,
                prebuilt_jars = depset(own_prebuilt, transitive = child_prebuilt_jars),
                is_maven_import = False,
                is_prebuilt = True,
            ),
            OutputGroupInfo(
                ide_info = depset(transitive = child_infos),
                ide_artifacts = prebuilt_artifacts,
            ),
        ]

    is_android = kind in ("android_library", "android_binary", "kt_android_library") or bool(custom_package)
    is_testonly = bool(getattr(ctx.rule.attr, "testonly", False)) or kind.endswith("_test")

    payload = {
        "label": str(target.label),
        "package": target.label.package,
        "name": target.label.name,
        "kind": kind,
        "custom_package": custom_package,
        "is_android": is_android,
        "is_testonly": is_testonly,
        "enable_compose": any(["compose" in p for p in plugins]),
        "enable_parcelize": any(["parcelize" in p for p in plugins]),
        "enable_serialization": any(["serialization" in p for p in plugins]),
        "srcs": sorted({s: True for s in src_files}.keys()),
        "srcjars": sorted({f.path: True for f in srcjar_files}.keys()),
        "manifest": manifest_path,
        "res_dirs": res_dirs,
        "gen_res_dirs": gen_res_dirs,
        "compile_jars": transitive_jars,
        "prebuilt_jars": sorted(all_prebuilt_jars.to_list()),
        "maven_coords": sorted(all_maven_coords.to_list()),
        "maven_repos": sorted(all_maven_repos.to_list()),
        "maven_jar_coords": maven_jar_coord_map,
        "direct_deps": sorted({d: True for d in direct_workspace_deps}.keys()),
    }

    out_json = ctx.actions.declare_file(target.label.name + ".ide-info.json")
    ctx.actions.write(out_json, json.encode(payload) + "\n")

    all_infos = depset([out_json], transitive = child_infos)
    all_artifacts = depset(
        srcjar_files + gen_res_files + local_jar_files,
        transitive = child_artifacts,
    )
    return [
        _IdeProjectInfo(
            infos = all_infos,
            artifacts = all_artifacts,
            maven_coords = all_maven_coords,
            maven_repos = all_maven_repos,
            maven_jar_coords = all_maven_jar_coords,
            prebuilt_jars = all_prebuilt_jars,
            is_maven_import = False,
            is_prebuilt = False,
        ),
        OutputGroupInfo(
            ide_info = all_infos,
            ide_artifacts = all_artifacts,
        ),
    ]

ide_project_info_aspect = aspect(
    implementation = _ide_project_info_aspect_impl,
    attr_aspects = ["deps", "exports", "associates", "transform_deps"],
)
