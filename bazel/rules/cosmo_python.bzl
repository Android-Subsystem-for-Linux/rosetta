"""Cosmopolitan Python (cosmo-python) Fat APE rules and host CPython launcher/pytest rules."""

load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3", "resolve_py3")
load(":staging.bzl", "expect_single_file")
load(":starlark_utils.bzl", "dedupe", "to_runfiles_path")

PyCosmoInfo = provider(
    doc = "Transitive Python sources, import roots, and pure-Python wheel closures.",
    fields = {
        "srcs": "depset[File]: transitive Python source files",
        "mapped_srcs": "depset[struct]: transitive struct(file = File, rel = str)",
        "import_roots": "depset[str]: transitive runfiles-relative import directories",
        "site_packages": "depset[File]: transitive unpacked wheel files",
        "site_package_roots": "depset[File]: transitive wheel .root marker files",
        "generated_dirs": "depset[File]: transitive generated Python package directories",
    },
)

def _strip_prefix(path, prefix):
    if not prefix:
        return path
    norm = prefix.rstrip("/") + "/"
    if not path.startswith(norm):
        fail("source file '{}' does not start with expected prefix '{}'".format(path, norm))
    return path[len(norm):]

def _pkg_import_prefix(label, strip_prefix):
    pkg_prefix = label.package
    if strip_prefix:
        return (pkg_prefix + "/" + strip_prefix).strip("/")
    return pkg_prefix

def _collect_py_cosmo_closure(
        deps,
        direct_srcs = [],
        src_prefix = "",
        extra_srcs = [],
        extra_prefix = "",
        site_packages = [],
        site_package_roots = [],
        generated_dirs = []):
    direct_mapped = []
    direct_roots = []
    if direct_srcs:
        direct_roots.append("_main/" + src_prefix if src_prefix else "_main")
        for f in direct_srcs:
            direct_mapped.append(struct(file = f, rel = _strip_prefix(f.short_path, src_prefix)))
    if extra_srcs:
        direct_roots.append("_main/" + extra_prefix if extra_prefix else "_main")
        for f in extra_srcs:
            direct_mapped.append(struct(file = f, rel = _strip_prefix(f.short_path, extra_prefix)))

    dep_infos = [d[PyCosmoInfo] for d in deps]
    return PyCosmoInfo(
        srcs = depset(
            direct = list(direct_srcs) + list(extra_srcs),
            transitive = [info.srcs for info in dep_infos],
        ),
        mapped_srcs = depset(
            direct = direct_mapped,
            transitive = [info.mapped_srcs for info in dep_infos],
        ),
        import_roots = depset(
            direct = direct_roots,
            transitive = [info.import_roots for info in dep_infos],
        ),
        site_packages = depset(
            direct = list(site_packages),
            transitive = [info.site_packages for info in dep_infos],
        ),
        site_package_roots = depset(
            direct = list(site_package_roots),
            transitive = [info.site_package_roots for info in dep_infos],
        ),
        generated_dirs = depset(
            direct = list(generated_dirs),
            transitive = [info.generated_dirs for info in dep_infos],
        ),
    )

def _py_cosmo_library_impl(ctx):
    src_prefix = _pkg_import_prefix(ctx.label, ctx.attr.src_strip_prefix)
    info = _collect_py_cosmo_closure(
        ctx.attr.deps,
        direct_srcs = ctx.files.srcs,
        src_prefix = src_prefix,
        site_packages = ctx.files.site_packages,
        site_package_roots = ctx.files.site_package_roots,
        generated_dirs = ctx.files.generated_dirs,
    )
    return [
        DefaultInfo(files = depset(ctx.files.srcs)),
        info,
    ]

py_cosmo_library = rule(
    implementation = _py_cosmo_library_impl,
    attrs = {
        "srcs": attr.label_list(default = [], allow_files = [".py"]),
        "src_strip_prefix": attr.string(default = ""),
        "deps": attr.label_list(default = [], providers = [PyCosmoInfo]),
        "site_packages": attr.label_list(default = [], allow_files = True),
        "site_package_roots": attr.label_list(default = [], allow_files = True),
        "generated_dirs": attr.label_list(default = [], allow_files = True),
    },
)

def _dedupe_mapped_srcs(mapped_list):
    seen = {}
    out = []
    for item in mapped_list:
        prev = seen.get(item.rel)
        if prev != None:
            if prev != item.file.path:
                fail("duplicate Python module path '{}': '{}' vs '{}'".format(item.rel, prev, item.file.path))
            continue
        seen[item.rel] = item.file.path
        out.append([item.file.path, item.rel])
    return out

CosmoLayerInfo = provider(
    doc = "Precompiled deterministic site-packages ZIP layer for cosmo_python_binary.",
    fields = {
        "archive": "File: precompiled site-packages ZIP archive",
        "base": "File: stripped cosmo-python base APE used to compile bytecode",
    },
)

_DEFAULT_STRIP_STDLIB_PREFIXES = [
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
]

def _cosmo_python_base_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.attr.name + ".base_manifest.json")
    py3 = resolve_exec_py3(ctx)
    spec = {
        "base": ctx.file.base.path,
        "output": out.path,
        "strip_stdlib_prefixes": list(ctx.attr.strip_stdlib_prefixes),
    }
    ctx.actions.write(output = manifest, content = json.encode(spec))
    ctx.actions.run(
        executable = py3.executable,
        arguments = [ctx.file._script.path, "base", manifest.path],
        inputs = [ctx.file._script, ctx.file.base, manifest],
        tools = [py3.files],
        outputs = [out],
        mnemonic = "CosmoPythonBase",
        progress_message = "Stripping Cosmopolitan Python base %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out]), executable = out)]

cosmo_python_base = rule(
    implementation = _cosmo_python_base_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        base = attr.label(mandatory = True, allow_single_file = True),
        out = attr.string(default = ""),
        strip_stdlib_prefixes = attr.string_list(default = _DEFAULT_STRIP_STDLIB_PREFIXES),
        _script = attr.label(
            default = Label("//bazel/rules:pack_cosmo_ape.py"),
            allow_single_file = True,
        ),
    ),
    executable = True,
)

def _cosmo_python_layer_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.name + ".cosmo_layer.zip")
    manifest = ctx.actions.declare_file(ctx.attr.name + ".layer_manifest.json")
    py3 = resolve_exec_py3(ctx)

    src_prefix = _pkg_import_prefix(ctx.label, ctx.attr.src_strip_prefix)
    closure = _collect_py_cosmo_closure(
        ctx.attr.deps,
        direct_srcs = ctx.files.srcs,
        src_prefix = src_prefix,
        site_packages = ctx.files.site_packages,
        site_package_roots = ctx.files.site_package_roots,
        generated_dirs = ctx.files.generated_dirs,
    )
    spec = {
        "base": ctx.file.base.path,
        "output": out.path,
        "srcs": _dedupe_mapped_srcs(closure.mapped_srcs.to_list()),
        "site_package_roots": dedupe([f.dirname for f in closure.site_package_roots.to_list()]),
        "generated_dirs": dedupe([f.path for f in closure.generated_dirs.to_list()]),
    }
    ctx.actions.write(output = manifest, content = json.encode(spec))
    inputs = depset(
        direct = [ctx.file._script, ctx.file.base, manifest],
        transitive = [
            closure.srcs,
            closure.site_packages,
            closure.site_package_roots,
            closure.generated_dirs,
        ],
    )
    ctx.actions.run(
        executable = py3.executable,
        arguments = [ctx.file._script.path, "layer", manifest.path],
        inputs = inputs,
        tools = [py3.files],
        outputs = [out],
        mnemonic = "CosmoPythonLayer",
        progress_message = "Precompiling Cosmopolitan Python layer %s" % ctx.label,
    )
    return [
        DefaultInfo(files = depset([out])),
        CosmoLayerInfo(archive = out, base = ctx.file.base),
    ]

cosmo_python_layer = rule(
    implementation = _cosmo_python_layer_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        base = attr.label(mandatory = True, allow_single_file = True),
        srcs = attr.label_list(default = [], allow_files = True),
        src_strip_prefix = attr.string(default = ""),
        deps = attr.label_list(default = [], providers = [PyCosmoInfo]),
        site_packages = attr.label_list(default = [], allow_files = True),
        site_package_roots = attr.label_list(default = [], allow_files = True),
        generated_dirs = attr.label_list(default = [], allow_files = True),
        _script = attr.label(
            default = Label("//bazel/rules:pack_cosmo_ape.py"),
            allow_single_file = True,
        ),
    ),
)

def _cosmo_python_binary_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.attr.name + ".pack_manifest.json")
    py3 = resolve_exec_py3(ctx)

    src_prefix = _pkg_import_prefix(ctx.label, ctx.attr.src_strip_prefix)
    extra_prefix = _pkg_import_prefix(ctx.label, ctx.attr.extra_src_strip_prefix)
    closure = _collect_py_cosmo_closure(
        ctx.attr.deps,
        direct_srcs = ctx.files.srcs,
        src_prefix = src_prefix,
        extra_srcs = ctx.files.extra_srcs,
        extra_prefix = extra_prefix,
        site_packages = ctx.files.site_packages,
        site_package_roots = ctx.files.site_package_roots,
        generated_dirs = ctx.files.generated_dirs,
    )

    mapped_srcs = _dedupe_mapped_srcs(closure.mapped_srcs.to_list())
    site_root_dirs = dedupe([f.dirname for f in closure.site_package_roots.to_list()])
    gen_dir_paths = dedupe([f.path for f in closure.generated_dirs.to_list()])
    layer_archives = [layer[CosmoLayerInfo].archive for layer in ctx.attr.layers]

    spec = {
        "base": ctx.file.base.path,
        "output": out.path,
        "entry_module": ctx.attr.entry_module,
        "layers": [f.path for f in layer_archives],
        "srcs": mapped_srcs,
        "site_package_roots": site_root_dirs,
        "generated_dirs": gen_dir_paths,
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
        ] + layer_archives + ([ctx.file.revision_file] if ctx.file.revision_file else []),
        transitive = [
            closure.srcs,
            closure.site_packages,
            closure.site_package_roots,
            closure.generated_dirs,
        ],
    )

    ctx.actions.run(
        executable = py3.executable,
        arguments = [ctx.file._script.path, "pack", manifest.path],
        inputs = inputs,
        tools = [py3.files],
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
    attrs = dict(
        EXEC_PYTHON_ATTR,
        base = attr.label(mandatory = True, allow_single_file = True),
        entry_module = attr.string(mandatory = True),
        layers = attr.label_list(default = [], providers = [CosmoLayerInfo]),
        srcs = attr.label_list(default = [], allow_files = True),
        src_strip_prefix = attr.string(default = ""),
        extra_srcs = attr.label_list(default = [], allow_files = True),
        extra_src_strip_prefix = attr.string(default = ""),
        deps = attr.label_list(default = [], providers = [PyCosmoInfo]),
        site_packages = attr.label_list(default = [], allow_files = True),
        site_package_roots = attr.label_list(default = [], allow_files = True),
        generated_dirs = attr.label_list(default = [], allow_files = True),
        revision_file = attr.label(allow_single_file = True),
        revision_module = attr.string(default = ""),
        out = attr.string(default = ""),
        strip_stdlib_prefixes = attr.string_list(default = []),
        _script = attr.label(
            default = Label("//bazel/rules:pack_cosmo_ape.py"),
            allow_single_file = True,
        ),
    ),
    executable = True,
)

def _write_launcher_wrapper(ctx, config_file, is_test, use_host_py, py3):
    is_windows = ctx.target_platform_has_constraint(
        ctx.attr._windows_constraint[platform_common.ConstraintValueInfo],
    )
    bootstrap_rf = to_runfiles_path(ctx.file._bootstrap.short_path)
    config_rf = to_runfiles_path(config_file.short_path)
    if use_host_py:
        interp_rf = to_runfiles_path(py3.interpreter.short_path) if py3.is_hermetic else ""
        interp_abs = "" if py3.is_hermetic else py3.executable
    else:
        interp_rf = to_runfiles_path(ctx.file.base.short_path)
        interp_abs = ""

    if is_windows:
        wrapper = ctx.actions.declare_file(ctx.label.name + ".cmd")
        test_env = ""
        if is_test:
            test_env = (
                'if defined TEST_TMPDIR set "TMPDIR=%TEST_TMPDIR%"\r\n' +
                'if defined TEST_TMPDIR set "TEMP=%TEST_TMPDIR%"\r\n' +
                'if defined TEST_TMPDIR set "TMP=%TEST_TMPDIR%"\r\n' +
                'if defined TEST_TMPDIR set "HOME=%TEST_TMPDIR%"\r\n'
            )
        resolve_interp = (
            'set "PY_INTERP={interp_abs}"\r\n'.format(interp_abs = interp_abs) if interp_abs else 'set "PY_INTERP="\r\n' +
                                                                                                  'if defined RUNFILES_DIR if exist "%RUNFILES_DIR%/{interp_rf}" set "PY_INTERP=%RUNFILES_DIR%/{interp_rf}"\r\n'.format(interp_rf = interp_rf) +
                                                                                                  "if not defined PY_INTERP if defined RUNFILES_MANIFEST_FILE (\r\n" +
                                                                                                  '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{interp_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "PY_INTERP=%%b"\r\n'.format(interp_rf = interp_rf) +
                                                                                                  ")\r\n"
        )
        ctx.actions.write(
            output = wrapper,
            is_executable = True,
            content = (
                "@echo off\r\n" +
                "setlocal EnableDelayedExpansion\r\n" +
                test_env +
                'if not defined RUNFILES_DIR if defined TEST_SRCDIR if exist "%TEST_SRCDIR%" set "RUNFILES_DIR=%TEST_SRCDIR%"\r\n' +
                'if not defined RUNFILES_DIR if exist "%~f0.runfiles" set "RUNFILES_DIR=%~f0.runfiles"\r\n' +
                'if not defined RUNFILES_MANIFEST_FILE if exist "%~f0.runfiles_manifest" set "RUNFILES_MANIFEST_FILE=%~f0.runfiles_manifest"\r\n' +
                resolve_interp +
                'set "BOOT="\r\n' +
                'set "CFG="\r\n' +
                "if defined RUNFILES_DIR (\r\n" +
                '  if exist "%RUNFILES_DIR%/{bootstrap_rf}" set "BOOT=%RUNFILES_DIR%/{bootstrap_rf}"\r\n' +
                '  if exist "%RUNFILES_DIR%/{config_rf}" set "CFG=%RUNFILES_DIR%/{config_rf}"\r\n' +
                ")\r\n" +
                "if not defined BOOT if defined RUNFILES_MANIFEST_FILE (\r\n" +
                '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{bootstrap_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "BOOT=%%b"\r\n' +
                '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{config_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "CFG=%%b"\r\n' +
                ")\r\n" +
                '"%PY_INTERP%" -I "%BOOT%" "%CFG%" %*\r\n'
            ).format(
                bootstrap_rf = bootstrap_rf,
                config_rf = config_rf,
            ),
        )
        return wrapper

    wrapper = ctx.actions.declare_file(ctx.label.name)
    test_env = ""
    if is_test:
        test_env = (
            'TMPDIR="${TEST_TMPDIR:-${TMPDIR:-/tmp}}"\n' +
            'HOME="${TEST_TMPDIR:-${HOME:-/tmp}}"\n' +
            "export TMPDIR HOME\n"
        )
    if use_host_py:
        exec_prefix = (
            'exec "${RUNFILES_DIR}/' + interp_rf + '"' if interp_rf else 'exec "' + interp_abs + '"'
        )
    else:
        exec_prefix = 'exec /bin/sh "${RUNFILES_DIR}/' + interp_rf + '"'
    ctx.actions.write(
        output = wrapper,
        is_executable = True,
        content = (
            "#!/bin/sh\n" +
            "set -eu\n" +
            'if [ -z "${RUNFILES_DIR:-}" ]; then\n' +
            '    if [ -n "${TEST_SRCDIR:-}" ] && [ -d "${TEST_SRCDIR}" ]; then\n' +
            '        RUNFILES_DIR="${TEST_SRCDIR}"\n' +
            '    elif [ -d "$0.runfiles" ]; then\n' +
            '        RUNFILES_DIR="$(cd "$0.runfiles" && pwd)"\n' +
            "    else\n" +
            '        RUNFILES_DIR="$PWD"\n' +
            "    fi\n" +
            "fi\n" +
            "export RUNFILES_DIR\n" +
            test_env +
            exec_prefix + ' -I "${RUNFILES_DIR}/' + bootstrap_rf + '" "${RUNFILES_DIR}/' + config_rf + '" "$@"\n'
        ),
    )
    return wrapper

def _build_launcher(ctx, *, is_test, mode, use_host_py):
    py3 = resolve_py3(ctx) if use_host_py else None
    src_prefix = _pkg_import_prefix(ctx.label, ctx.attr.src_strip_prefix)
    closure = _collect_py_cosmo_closure(
        ctx.attr.deps,
        direct_srcs = ctx.files.srcs,
        src_prefix = src_prefix,
        site_packages = ctx.files.site_packages,
        site_package_roots = ctx.files.site_package_roots,
        generated_dirs = ctx.files.generated_dirs,
    )

    data_map = {}
    data_files = list(ctx.files.data)
    data_runfiles = [d[DefaultInfo].default_runfiles for d in ctx.attr.data]
    for target, key in ctx.attr.data_paths.items():
        f = expect_single_file(target, "data_paths for key '{}'".format(key))
        data_map[key] = to_runfiles_path(f.short_path)
        data_files.append(f)
        data_runfiles.append(target[DefaultInfo].default_runfiles)

    spec = {
        "mode": mode,
        "entry_module": ctx.attr.entry_module if mode == "module" else "",
        "import_roots": dedupe(closure.import_roots.to_list()),
        "site_package_root_markers": dedupe([to_runfiles_path(f.short_path) for f in closure.site_package_roots.to_list()]),
        "generated_dirs": dedupe([to_runfiles_path(f.short_path) for f in closure.generated_dirs.to_list()]),
        "data_paths": data_map,
        "config": dict(ctx.attr.env_config),
    }
    if mode == "pytest":
        spec["test_files"] = [
            to_runfiles_path(f.short_path)
            for f in ctx.files.srcs
            if f.basename not in ("__init__.py", "conftest.py")
        ]
        spec["pytest_args"] = list(ctx.attr.pytest_args)

    config_file = ctx.actions.declare_file(ctx.label.name + ".launcher_config.json")
    ctx.actions.write(output = config_file, content = json.encode(spec))

    wrapper = _write_launcher_wrapper(ctx, config_file, is_test, use_host_py, py3)

    direct_files = [
        ctx.file._bootstrap,
        config_file,
    ] + data_files
    transitive_list = [
        closure.srcs,
        closure.site_packages,
        closure.site_package_roots,
        closure.generated_dirs,
    ]
    if use_host_py:
        transitive_list.append(py3.files)
    else:
        direct_files.append(ctx.file.base)

    runfiles = ctx.runfiles(
        files = direct_files,
        transitive_files = depset(transitive = transitive_list),
    )
    for rf in data_runfiles:
        runfiles = runfiles.merge(rf)

    return [DefaultInfo(
        files = depset([wrapper, config_file]),
        executable = wrapper,
        runfiles = runfiles,
    )]

def _cosmo_python_launcher_impl(ctx):
    return _build_launcher(ctx, is_test = False, mode = "module", use_host_py = False)

def _cosmo_python_test_impl(ctx):
    mode = ctx.attr.runner
    if mode == "module" and not ctx.attr.entry_module:
        fail("cosmo_python_test with runner='module' requires entry_module")
    return _build_launcher(ctx, is_test = True, mode = mode, use_host_py = False)

def _py_host_launcher_impl(ctx):
    return _build_launcher(ctx, is_test = False, mode = "module", use_host_py = True)

def _py_host_test_impl(ctx):
    mode = ctx.attr.runner
    if mode == "module" and not ctx.attr.entry_module:
        fail("py_host_test with runner='module' requires entry_module")
    return _build_launcher(ctx, is_test = True, mode = mode, use_host_py = True)

_COMMON_HOST_LAUNCHER_ATTRS = {
    "srcs": attr.label_list(default = [], allow_files = True),
    "src_strip_prefix": attr.string(default = ""),
    "deps": attr.label_list(default = [], providers = [PyCosmoInfo]),
    "site_packages": attr.label_list(default = [], allow_files = True),
    "site_package_roots": attr.label_list(default = [], allow_files = True),
    "generated_dirs": attr.label_list(default = [], allow_files = True),
    "data": attr.label_list(default = [], allow_files = True),
    "data_paths": attr.label_keyed_string_dict(default = {}, allow_files = True),
    "env_config": attr.string_dict(default = {}),
    "_bootstrap": attr.label(
        default = Label("//bazel/rules:cosmo_launcher_bootstrap.py"),
        allow_single_file = True,
    ),
    "_windows_constraint": attr.label(default = Label("@platforms//os:windows")),
}

_COMMON_LAUNCHER_ATTRS = dict(
    _COMMON_HOST_LAUNCHER_ATTRS,
    base = attr.label(default = Label("@cosmo_python//file"), allow_single_file = True),
)

cosmo_python_launcher = rule(
    implementation = _cosmo_python_launcher_impl,
    attrs = dict(
        _COMMON_LAUNCHER_ATTRS,
        entry_module = attr.string(mandatory = True),
    ),
    executable = True,
)

cosmo_python_test = rule(
    implementation = _cosmo_python_test_impl,
    attrs = dict(
        _COMMON_LAUNCHER_ATTRS,
        entry_module = attr.string(default = ""),
        runner = attr.string(default = "pytest", values = ["pytest", "module"]),
        pytest_args = attr.string_list(default = []),
    ),
    test = True,
)

py_host_launcher = rule(
    implementation = _py_host_launcher_impl,
    attrs = dict(
        _COMMON_HOST_LAUNCHER_ATTRS,
        entry_module = attr.string(mandatory = True),
    ),
    executable = True,
    toolchains = ["@rules_python//python:toolchain_type"],
)

py_host_test = rule(
    implementation = _py_host_test_impl,
    attrs = dict(
        _COMMON_HOST_LAUNCHER_ATTRS,
        entry_module = attr.string(default = ""),
        runner = attr.string(default = "pytest", values = ["pytest", "module"]),
        pytest_args = attr.string_list(default = []),
    ),
    test = True,
    toolchains = ["@rules_python//python:toolchain_type"],
)
