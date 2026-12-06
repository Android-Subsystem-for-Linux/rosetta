"""Generic Bazel Aspect exporting Kotlin/Android module metadata, srcjars, and compile JARs for IDE sync."""

load("@rules_java//java/common:java_info.bzl", "JavaInfo")

_IdeProjectInfo = provider(
    doc = "Transitive IDE projection descriptors and materialized artifacts.",
    fields = {
        "infos": "depset[File] of .ide-info.json descriptors.",
        "artifacts": "depset[File] of .srcjar and compile-time .jar files needed by the IDE.",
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

def _ide_project_info_aspect_impl(target, ctx):
    # Skip external repositories; their compile JARs are already collected via JavaInfo.
    if target.label.repo_name != "":
        return [_IdeProjectInfo(infos = depset(), artifacts = depset())]

    child_infos = []
    child_artifacts = []
    direct_workspace_deps = []
    for attr_name in ("deps", "exports", "associates", "transform_deps"):
        if hasattr(ctx.rule.attr, attr_name):
            val = getattr(ctx.rule.attr, attr_name)
            items = val if type(val) == "list" else ([val] if val else [])
            for dep in items:
                if _IdeProjectInfo in dep:
                    child_infos.append(dep[_IdeProjectInfo].infos)
                    child_artifacts.append(dep[_IdeProjectInfo].artifacts)
                if dep.label.repo_name == "":
                    direct_workspace_deps.append(str(dep.label))

    if JavaInfo not in target:
        return [
            _IdeProjectInfo(
                infos = depset(transitive = child_infos),
                artifacts = depset(transitive = child_artifacts),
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
                    elif f.is_source and (f.path.endswith(".kt") or f.path.endswith(".java")):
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
    own_jars = sorted({f.path: True for f in java_info.compile_jars.to_list()}.keys())
    transitive_jars = sorted({f.path: True for f in java_info.transitive_compile_time_jars.to_list()}.keys())

    kind = ctx.rule.kind
    is_android = kind in ("android_library", "android_binary", "kt_android_library") or bool(custom_package)
    is_testonly = bool(getattr(ctx.rule.attr, "testonly", False))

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
        "own_jars": own_jars,
        "compile_jars": transitive_jars,
        "direct_deps": sorted({d: True for d in direct_workspace_deps}.keys()),
    }

    out_json = ctx.actions.declare_file(target.label.name + ".ide-info.json")
    ctx.actions.write(out_json, json.encode(payload) + "\n")

    all_infos = depset([out_json], transitive = child_infos)
    all_artifacts = depset(
        srcjar_files + gen_res_files,
        transitive = [java_info.transitive_compile_time_jars] + child_artifacts,
    )
    return [
        _IdeProjectInfo(infos = all_infos, artifacts = all_artifacts),
        OutputGroupInfo(
            ide_info = all_infos,
            ide_artifacts = all_artifacts,
        ),
    ]

ide_project_info_aspect = aspect(
    implementation = _ide_project_info_aspect_impl,
    attr_aspects = ["deps", "exports", "associates", "transform_deps"],
)
