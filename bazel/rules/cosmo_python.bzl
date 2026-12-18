"""Cosmopolitan Python (cosmo-python) library, Fat APE, launcher, and pytest rules."""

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

def _to_rf(short_path):
    if short_path.startswith("../"):
        return short_path[3:]
    return "_main/" + short_path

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

def _dedupe_strs(items):
    seen = {}
    out = []
    for item in items:
        if item not in seen:
            seen[item] = True
            out.append(item)
    return out

def _cosmo_python_binary_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out if ctx.attr.out else ctx.label.name)
    manifest = ctx.actions.declare_file(ctx.attr.name + ".pack_manifest.json")
    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path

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
    site_root_dirs = _dedupe_strs([f.dirname for f in closure.site_package_roots.to_list()])
    gen_dir_paths = _dedupe_strs([f.path for f in closure.generated_dirs.to_list()])

    spec = {
        "base": ctx.file.base.path,
        "output": out.path,
        "entry_module": ctx.attr.entry_module,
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
        ] + ([ctx.file.revision_file] if ctx.file.revision_file else []),
        transitive = [
            closure.srcs,
            closure.site_packages,
            closure.site_package_roots,
            closure.generated_dirs,
        ],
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
        "srcs": attr.label_list(default = [], allow_files = True),
        "src_strip_prefix": attr.string(default = ""),
        "extra_srcs": attr.label_list(default = [], allow_files = True),
        "extra_src_strip_prefix": attr.string(default = ""),
        "deps": attr.label_list(default = [], providers = [PyCosmoInfo]),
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

def _write_launcher_wrapper(ctx, config_file, is_test):
    is_windows = ctx.target_platform_has_constraint(
        ctx.attr._windows_constraint[platform_common.ConstraintValueInfo],
    )
    cosmo_rf = _to_rf(ctx.file.base.short_path)
    bootstrap_rf = _to_rf(ctx.file._bootstrap.short_path)
    config_rf = _to_rf(config_file.short_path)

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
                'set "COSMO="\r\n' +
                'set "BOOT="\r\n' +
                'set "CFG="\r\n' +
                "if defined RUNFILES_DIR (\r\n" +
                '  if exist "%RUNFILES_DIR%/{cosmo_rf}" set "COSMO=%RUNFILES_DIR%/{cosmo_rf}"\r\n' +
                '  if exist "%RUNFILES_DIR%/{bootstrap_rf}" set "BOOT=%RUNFILES_DIR%/{bootstrap_rf}"\r\n' +
                '  if exist "%RUNFILES_DIR%/{config_rf}" set "CFG=%RUNFILES_DIR%/{config_rf}"\r\n' +
                ")\r\n" +
                "if not defined COSMO if defined RUNFILES_MANIFEST_FILE (\r\n" +
                '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{cosmo_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "COSMO=%%b"\r\n' +
                '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{bootstrap_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "BOOT=%%b"\r\n' +
                '  for /f "tokens=1,* delims= " %%a in (\'findstr /b /c:"{config_rf} " "%RUNFILES_MANIFEST_FILE%"\') do set "CFG=%%b"\r\n' +
                ")\r\n" +
                '"%COSMO%" -I "%BOOT%" "%CFG%" %*\r\n'
            ).format(
                cosmo_rf = cosmo_rf,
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
            'exec /bin/sh "${RUNFILES_DIR}/' + cosmo_rf + '" -I "${RUNFILES_DIR}/' + bootstrap_rf + '" "${RUNFILES_DIR}/' + config_rf + '" "$@"\n'
        ),
    )
    return wrapper

def _build_cosmo_launcher(ctx, *, is_test, mode):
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
        files = target[DefaultInfo].files.to_list()
        if len(files) != 1:
            fail("data_paths target '{}' for key '{}' must provide exactly 1 file, got {}".format(
                target.label,
                key,
                len(files),
            ))
        data_map[key] = _to_rf(files[0].short_path)
        data_files.append(files[0])
        data_runfiles.append(target[DefaultInfo].default_runfiles)

    spec = {
        "mode": mode,
        "entry_module": ctx.attr.entry_module if mode == "module" else "",
        "import_roots": _dedupe_strs(closure.import_roots.to_list()),
        "site_package_root_markers": _dedupe_strs([_to_rf(f.short_path) for f in closure.site_package_roots.to_list()]),
        "generated_dirs": _dedupe_strs([_to_rf(f.short_path) for f in closure.generated_dirs.to_list()]),
        "data_paths": data_map,
        "config": dict(ctx.attr.env_config),
    }
    if mode == "pytest":
        spec["test_files"] = [
            _to_rf(f.short_path)
            for f in ctx.files.srcs
            if f.basename not in ("__init__.py", "conftest.py")
        ]
        spec["pytest_args"] = list(ctx.attr.pytest_args)

    config_file = ctx.actions.declare_file(ctx.label.name + ".launcher_config.json")
    ctx.actions.write(output = config_file, content = json.encode(spec))

    wrapper = _write_launcher_wrapper(ctx, config_file, is_test)

    runfiles = ctx.runfiles(
        files = [
            ctx.file.base,
            ctx.file._bootstrap,
            config_file,
        ] + data_files,
        transitive_files = depset(
            transitive = [
                closure.srcs,
                closure.site_packages,
                closure.site_package_roots,
                closure.generated_dirs,
            ],
        ),
    )
    for rf in data_runfiles:
        runfiles = runfiles.merge(rf)

    return [DefaultInfo(
        files = depset([wrapper, config_file]),
        executable = wrapper,
        runfiles = runfiles,
    )]

def _cosmo_python_launcher_impl(ctx):
    return _build_cosmo_launcher(ctx, is_test = False, mode = "module")

def _cosmo_python_test_impl(ctx):
    mode = ctx.attr.runner
    if mode == "module" and not ctx.attr.entry_module:
        fail("cosmo_python_test with runner='module' requires entry_module")
    return _build_cosmo_launcher(ctx, is_test = True, mode = mode)

_COMMON_LAUNCHER_ATTRS = {
    "base": attr.label(default = Label("@cosmo_python//file"), allow_single_file = True),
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
