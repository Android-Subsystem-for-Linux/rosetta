"""Deterministic Cosmopolitan Python (cosmo-python) Fat APE packaging rule."""


def _strip_prefix(path, prefix):
    if not prefix:
        return path
    norm = prefix.rstrip("/") + "/"
    if not path.startswith(norm):
        fail("source file '{}' does not start with expected prefix '{}'".format(path, norm))
    return path[len(norm):]


def _cosmo_python_binary_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.attr.name + ".pack_manifest.json")
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

    pkg_prefix = ctx.label.package
    src_prefix = (
        (pkg_prefix + "/" + ctx.attr.src_strip_prefix).strip("/")
        if ctx.attr.src_strip_prefix
        else pkg_prefix
    )
    extra_prefix = (
        (pkg_prefix + "/" + ctx.attr.extra_src_strip_prefix).strip("/")
        if ctx.attr.extra_src_strip_prefix
        else pkg_prefix
    )

    mapped_srcs = []
    for f in ctx.files.srcs:
        mapped_srcs.append([f.path, _strip_prefix(f.short_path, src_prefix)])
    for f in ctx.files.extra_srcs:
        mapped_srcs.append([f.path, _strip_prefix(f.short_path, extra_prefix)])

    spec = {
        "base": ctx.file.base.path,
        "output": out.path,
        "entry_module": ctx.attr.entry_module,
        "srcs": mapped_srcs,
        "site_package_roots": [f.dirname for f in ctx.files.site_package_roots],
        "generated_dirs": [f.path for f in ctx.files.generated_dirs],
        "revision_file": ctx.file.revision_file.path if ctx.file.revision_file else "",
        "revision_module": ctx.attr.revision_module,
        "strip_stdlib_prefixes": list(ctx.attr.strip_stdlib_prefixes),
    }
    ctx.actions.write(output = manifest, content = json.encode(spec))

    inputs = depset(
        direct = [
            ctx.file._script,
            ctx.file.base,
            manifest,
        ] + ctx.files.srcs + ctx.files.extra_srcs + ctx.files.site_packages + ctx.files.site_package_roots + ctx.files.generated_dirs + ([ctx.file.revision_file] if ctx.file.revision_file else []),
    )

    ctx.actions.run(
        executable = py_exe,
        arguments = [ctx.file._script.path, manifest.path],
        inputs = inputs,
        outputs = [out],
        mnemonic = "CosmoPythonPack",
        progress_message = "Packing Cosmopolitan Python Fat APE %s" % ctx.label,
    )
    return [DefaultInfo(
        files = depset([out]),
        executable = out,
    )]


cosmo_python_binary = rule(
    implementation = _cosmo_python_binary_impl,
    attrs = {
        "base": attr.label(mandatory = True, allow_single_file = True),
        "entry_module": attr.string(mandatory = True),
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "src_strip_prefix": attr.string(default = ""),
        "extra_srcs": attr.label_list(default = [], allow_files = True),
        "extra_src_strip_prefix": attr.string(default = ""),
        "site_packages": attr.label_list(default = [], allow_files = True),
        "site_package_roots": attr.label_list(default = [], allow_files = True),
        "generated_dirs": attr.label_list(default = [], allow_files = True),
        "revision_file": attr.label(allow_single_file = True),
        "revision_module": attr.string(default = ""),
        "out": attr.string(default = ""),
        "strip_stdlib_prefixes": attr.string_list(default = [
            "config-3.",
            "ensurepip/",
            "idlelib/",
            "lib2to3/",
            "pydoc_data/",
            "site-packages/pip",
            "test/",
            "tkinter/",
            "turtledemo/",
            "turtle.py",
            "turtle.pyc",
        ]),
        "_script": attr.label(
            default = Label("//bazel/rules:pack_cosmo_ape.py"),
            allow_single_file = True,
        ),
    },
    executable = True,
    toolchains = ["@rules_python//python:toolchain_type"],
)
