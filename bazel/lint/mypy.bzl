"""Generic Bazel test rule running mypy --strict inside the hermetic host CPython runtime."""

load("//bazel/rules:cosmo_python.bzl", "PyCosmoInfo")
load("//bazel/rules:py_toolchain.bzl", "resolve_py3")
load("//bazel/rules:starlark_utils.bzl", "dedupe", "to_runfiles_path")
load(":common.bzl", "write_runfiles_python_wrapper")

def _mypy_test_impl(ctx):
    py3 = resolve_py3(ctx)

    check_dep_infos = [d[PyCosmoInfo] for d in ctx.attr.check_deps]
    dep_infos = [d[PyCosmoInfo] for d in ctx.attr.deps]
    all_infos = check_dep_infos + dep_infos

    pkg_prefix = ctx.label.package
    src_prefix = (
        (pkg_prefix + "/" + ctx.attr.src_strip_prefix).strip("/") if ctx.attr.src_strip_prefix else pkg_prefix
    )
    direct_import_roots = []
    if ctx.files.srcs and ctx.attr.src_strip_prefix:
        direct_import_roots.append("_main/" + src_prefix)

    import_roots = dedupe(
        direct_import_roots +
        [r for info in all_infos for r in info.import_roots.to_list()],
    )
    generated_dirs = dedupe(
        [to_runfiles_path(f.short_path) for f in ctx.files.generated_dirs] +
        [to_runfiles_path(f.short_path) for info in all_infos for f in info.generated_dirs.to_list()],
    )
    runtime_root_markers = dedupe(
        [to_runfiles_path(f.short_path) for f in ctx.files.runtime_roots] +
        [to_runfiles_path(f.short_path) for info in all_infos for f in info.site_package_roots.to_list()],
    )
    dev_root_markers = dedupe([to_runfiles_path(f.short_path) for f in ctx.files.dev_roots])

    # Only typecheck files owned by `check_deps` (their direct DefaultInfo.files) and `srcs`.
    target_files = []
    for d in ctx.attr.check_deps:
        target_files.extend(d[DefaultInfo].files.to_list())
    target_files.extend(ctx.files.srcs)
    targets = dedupe([to_runfiles_path(f.short_path) for f in target_files if f.extension == "py"])

    spec = {
        "config": to_runfiles_path(ctx.file.config.short_path),
        "python_version": ctx.attr.python_version,
        "import_roots": import_roots,
        "generated_dirs": generated_dirs,
        "runtime_root_markers": runtime_root_markers,
        "dev_root_markers": dev_root_markers,
        "targets": targets,
    }
    config_json = ctx.actions.declare_file(ctx.label.name + ".mypy_config.json")
    ctx.actions.write(output = config_json, content = json.encode(spec))

    wrapper = write_runfiles_python_wrapper(
        ctx,
        py3,
        ctx.file._script,
        ['"$RUNFILES_DIR/{}"'.format(to_runfiles_path(config_json.short_path))],
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.file._script,
            ctx.file.config,
            config_json,
        ] + ctx.files.srcs + ctx.files.generated_dirs + ctx.files.runtime_packages + ctx.files.runtime_roots + ctx.files.dev_packages + ctx.files.dev_roots,
        transitive_files = depset(
            transitive = (
                [py3.files] +
                [info.srcs for info in all_infos] +
                [info.site_packages for info in all_infos] +
                [info.site_package_roots for info in all_infos] +
                [info.generated_dirs for info in all_infos]
            ),
        ),
    )
    return [DefaultInfo(
        executable = wrapper,
        runfiles = runfiles,
    )]

mypy_test = rule(
    implementation = _mypy_test_impl,
    test = True,
    attrs = {
        "srcs": attr.label_list(default = [], allow_files = [".py"]),
        "src_strip_prefix": attr.string(default = ""),
        "check_deps": attr.label_list(default = [], providers = [PyCosmoInfo]),
        "deps": attr.label_list(default = [], providers = [PyCosmoInfo]),
        "generated_dirs": attr.label_list(default = [], allow_files = True),
        "runtime_packages": attr.label_list(default = [], allow_files = True),
        "runtime_roots": attr.label_list(default = [], allow_files = True),
        "dev_packages": attr.label_list(default = [Label("@py_deps//:dev")], allow_files = True),
        "dev_roots": attr.label_list(default = [Label("@py_deps//:dev_roots")], allow_files = True),
        "config": attr.label(default = Label("//:pyproject.toml"), allow_single_file = True),
        "python_version": attr.string(default = ""),
        "_script": attr.label(default = Label("//bazel/lint:run_mypy.py"), allow_single_file = True),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
