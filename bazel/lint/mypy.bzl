"""Generic Bazel test macro running mypy --strict inside the hermetic host CPython runtime."""

load("@rules_python//python:defs.bzl", "PyInfo", "py_test")
load("//bazel/rules:starlark_utils.bzl", "dedupe", "to_runfiles_path")

_DEFAULT_DEV_DEPS = [
    "@host_pypi//mypy",
    "@host_pypi//pytest",
    "@host_pypi//types_protobuf",
    "@host_pypi//types_tabulate",
]

def _mypy_config_impl(ctx):
    check_dep_infos = [d[PyInfo] for d in ctx.attr.check_deps]
    dep_infos = [d[PyInfo] for d in ctx.attr.deps]
    dev_infos = [d[PyInfo] for d in ctx.attr.dev_deps]
    all_runtime_infos = check_dep_infos + dep_infos

    pkg_prefix = ctx.label.package
    src_prefix = (
        (pkg_prefix + "/" + ctx.attr.src_strip_prefix).strip("/") if ctx.attr.src_strip_prefix else pkg_prefix
    )
    direct_import_roots = []
    if ctx.files.srcs and ctx.attr.src_strip_prefix:
        direct_import_roots.append("_main/" + src_prefix)

    raw_runtime_roots = dedupe([r for info in all_runtime_infos for r in info.imports.to_list()])
    import_roots = dedupe(
        direct_import_roots + [
            r
            for r in raw_runtime_roots
            if r == "_main" or r.startswith("_main/")
        ],
    )
    runtime_dep_roots = [
        r
        for r in raw_runtime_roots
        if r != "_main" and not r.startswith("_main/")
    ]
    dev_dep_roots = dedupe([r for info in dev_infos for r in info.imports.to_list()])
    generated_dirs = dedupe([to_runfiles_path(f.short_path) for f in ctx.files.generated_dirs])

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
        "runtime_dep_roots": runtime_dep_roots,
        "dev_dep_roots": dev_dep_roots,
        "targets": targets,
    }
    config_json = ctx.actions.declare_file(ctx.label.name + ".mypy_config.json")
    ctx.actions.write(output = config_json, content = json.encode(spec))
    return [DefaultInfo(files = depset([config_json]))]

_mypy_config = rule(
    implementation = _mypy_config_impl,
    attrs = {
        "srcs": attr.label_list(default = [], allow_files = [".py"]),
        "src_strip_prefix": attr.string(default = ""),
        "check_deps": attr.label_list(default = [], providers = [PyInfo]),
        "deps": attr.label_list(default = [], providers = [PyInfo]),
        "dev_deps": attr.label_list(
            default = [Label(d) for d in _DEFAULT_DEV_DEPS],
            providers = [PyInfo],
        ),
        "generated_dirs": attr.label_list(default = [], allow_files = True),
        "config": attr.label(default = Label("//:pyproject.toml"), allow_single_file = True),
        "python_version": attr.string(default = ""),
    },
)

def mypy_test(
        name,
        srcs = [],
        src_strip_prefix = "",
        check_deps = [],
        deps = [],
        generated_dirs = [],
        config = "//:pyproject.toml",
        python_version = "",
        **kwargs):
    config_name = "_" + name + "_config"
    _mypy_config(
        name = config_name,
        srcs = srcs,
        src_strip_prefix = src_strip_prefix,
        check_deps = check_deps,
        deps = deps,
        generated_dirs = generated_dirs,
        config = config,
        python_version = python_version,
        testonly = True,
    )
    py_test(
        name = name,
        args = ["$(rlocationpath :%s)" % config_name],
        data = [
            ":" + config_name,
            config,
        ] + list(srcs) + list(generated_dirs),
        main_module = "bazel.lint.run_mypy",
        deps = dedupe(
            ["//bazel/lint:lint_scripts_lib"] +
            _DEFAULT_DEV_DEPS +
            list(check_deps) +
            list(deps),
        ),
        **kwargs,
    )
