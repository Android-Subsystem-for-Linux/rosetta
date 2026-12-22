"""Guardrail preventing duplicate external toolchains and libraries in Bazel."""

import ast
import json
import pathlib
import sys
import tomllib

BANNED_MODULES = (
    "toolchains_llvm",
    "llvm-project",
    "rules_foreign_cc",
    "rules_android_ndk",
    "rules_rust_bindgen",
    "vulkan_headers",
    "aspect_rules_js",
    "aspect_rules_esbuild",
    "aspect_rules_ts",
    "rules_oci",
    "meson",
    "pkgconf",
)

PYTHON_EXTENSION = "@rules_python//python/extensions:python.bzl"

# Only cosmo-python distribution closures (devtools Fat APE + pure-Python pytest group) require
# py3-none-any wheels; host CPython dev/build tools such as mypy may use native platform wheels.
COSMO_PURE_PYTHON_MEMBERS = frozenset({"asl-devtools-common", "devtools-cli"})
COSMO_PURE_PYTHON_DEV_GROUPS = frozenset({"test"})

BANNED_PYTHON_PACKAGES = frozenset(
    {
        "buf",
        "bufbuild",
        "grpcio",
        "grpcio-tools",
        "mypy-protobuf",
        "protoc",
        "protoc-bin-vendored",
        "protoc-wheel-0",
        "pywin32",
    }
)


def _norm_py_name(name: str) -> str:
    return name.lower().replace("_", "-").replace(".", "-")


def _is_local_source(source: object) -> bool:
    return isinstance(source, dict) and any(
        k in source for k in ("virtual", "editable", "directory")
    )


def _extract_dep_names(entries: object) -> list[str]:
    if not isinstance(entries, list):
        return []
    out: list[str] = []
    for dep in entries:
        if isinstance(dep, dict) and dep.get("name"):
            out.append(_norm_py_name(str(dep["name"])))
    return out


def _check_uv_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    packages = data.get("package", [])
    by_name: dict[str, list[dict[str, object]]] = {}
    local_pkgs: list[dict[str, object]] = []

    for pkg in packages:
        if not isinstance(pkg, dict):
            continue
        raw_name = str(pkg.get("name", ""))
        norm = _norm_py_name(raw_name)
        by_name.setdefault(norm, []).append(pkg)
        if norm in BANNED_PYTHON_PACKAGES:
            errors.append(
                f"{lock_path}: contains banned duplicate protobuf/buf/native package '{raw_name}'"
            )
        if _is_local_source(pkg.get("source")):
            local_pkgs.append(pkg)

    if not local_pkgs:
        errors.append(f"{lock_path}: missing virtual/editable workspace packages")
        return

    # Walk cosmo-python runtime closures and pure-Python dev test groups, forbidding any
    # external package without a pure-Python wheel (host CPython tools such as mypy may use
    # platform wheels).
    queue: list[str] = []
    for local_pkg in local_pkgs:
        local_name = _norm_py_name(str(local_pkg.get("name", "")))
        if local_name in COSMO_PURE_PYTHON_MEMBERS:
            queue.extend(_extract_dep_names(local_pkg.get("dependencies")))
        dev_deps = local_pkg.get("dev-dependencies")
        if isinstance(dev_deps, dict):
            for group_name, group_entries in dev_deps.items():
                if _norm_py_name(str(group_name)) in COSMO_PURE_PYTHON_DEV_GROUPS:
                    queue.extend(_extract_dep_names(group_entries))

    seen: set[str] = set()
    while queue:
        cur = queue.pop(0)
        if cur in seen:
            continue
        seen.add(cur)
        pkgs = by_name.get(cur)
        if not pkgs:
            errors.append(f"{lock_path}: dependency '{cur}' missing from lockfile")
            continue
        for pkg in pkgs:
            if not _is_local_source(pkg.get("source")):
                wheels = pkg.get("wheels", [])
                wheel_urls = [
                    str(w.get("url", ""))
                    for w in (wheels if isinstance(wheels, list) else [])
                    if isinstance(w, dict)
                ]
                if not any(
                    u.endswith("-py3-none-any.whl") or u.endswith("-py2.py3-none-any.whl")
                    for u in wheel_urls
                ):
                    ver = pkg.get("version")
                    label = f"{cur}=={ver}" if ver else cur
                    errors.append(
                        f"{lock_path}: cosmo-python closure package '{label}' has no pure-Python py3-none-any.whl"
                    )
            for nxt in _extract_dep_names(pkg.get("dependencies")):
                if nxt not in seen:
                    queue.append(nxt)


def _str_arg(call: ast.Call, pos: int, kw: str) -> str | None:
    for keyword in call.keywords:
        if keyword.arg == kw:
            if isinstance(keyword.value, ast.Constant) and isinstance(keyword.value.value, str):
                return keyword.value.value
            return None
    if 0 <= pos < len(call.args):
        arg = call.args[pos]
        if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
            return arg.value
    return None


def _resolve_include_label(root_dir: pathlib.Path, label: str) -> pathlib.Path | None:
    if not label.startswith("//") or ":" not in label:
        return None
    pkg, name = label[2:].split(":", 1)
    if not name or ".." in pkg.split("/") or "/" in name:
        return None
    return (root_dir / pkg / name) if pkg else (root_dir / name)


def _collect_module_files(
    path: pathlib.Path,
    root_dir: pathlib.Path,
    visited: set[pathlib.Path],
    out: list[tuple[pathlib.Path, str, ast.Module]],
    errors: list[str],
) -> None:
    key = path.resolve()
    if key in visited:
        return
    visited.add(key)

    source = path.read_text(encoding="utf-8")
    tree = ast.parse(source, filename=str(path))
    out.append((path, source, tree))

    for node in ast.walk(tree):
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "include"
        ):
            label = _str_arg(node, 0, "label")
            if not label:
                errors.append(f"{path}:{node.lineno}: include() requires a string label")
                continue
            inc_path = _resolve_include_label(root_dir, label)
            if inc_path is None or not inc_path.is_file():
                errors.append(f"{path}:{node.lineno}: cannot read included module file '{label}'")
                continue
            _collect_module_files(inc_path, root_dir, visited, out, errors)


def _check_module_file(
    path: pathlib.Path,
    root_dir: pathlib.Path,
    visited: set[pathlib.Path],
    python_versions: set[str],
    errors: list[str],
) -> list[tuple[pathlib.Path, str, ast.Module]]:
    module_files: list[tuple[pathlib.Path, str, ast.Module]] = []
    _collect_module_files(path, root_dir, visited, module_files, errors)

    for mod_path, _source, tree in module_files:
        py_ext_vars: set[str] = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call):
                if (
                    isinstance(node.value.func, ast.Name)
                    and node.value.func.id == "use_extension"
                    and _str_arg(node.value, 0, "extension_bzl_file") == PYTHON_EXTENSION
                ):
                    for target in node.targets:
                        if isinstance(target, ast.Name):
                            py_ext_vars.add(target.id)

        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            if isinstance(node.func, ast.Name):
                fname = node.func.id
                if fname == "bazel_dep":
                    mod = _str_arg(node, 0, "name")
                    if mod in BANNED_MODULES:
                        errors.append(
                            f"{mod_path}:{node.lineno}: declares banned duplicate module: {mod}"
                        )
                elif fname in (
                    "single_version_override",
                    "git_override",
                    "archive_override",
                    "local_path_override",
                ):
                    mod = _str_arg(node, 0, "module_name")
                    if mod in BANNED_MODULES:
                        errors.append(
                            f"{mod_path}:{node.lineno}: overrides banned duplicate module: {mod}"
                        )
            elif (
                isinstance(node.func, ast.Attribute)
                and node.func.attr == "toolchain"
                and isinstance(node.func.value, ast.Name)
                and node.func.value.id in py_ext_vars
            ):
                ver = _str_arg(node, 0, "python_version")
                if ver:
                    python_versions.add(ver)

    return module_files


def _parse_bzl_string_constants(path: pathlib.Path) -> dict[str, str]:
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    values: dict[str, str] = {}
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
            and isinstance(stmt.value, ast.Constant)
            and isinstance(stmt.value.value, str)
        ):
            values[stmt.targets[0].id] = stmt.value.value
    return values


def _check_android_versions_sync(
    module_path: pathlib.Path,
    versions_path: pathlib.Path,
    errors: list[str],
    module_files: list[tuple[pathlib.Path, str, ast.Module]] | None = None,
) -> None:
    versions = _parse_bzl_string_constants(versions_path)
    if module_files is None:
        module_files = []
        _collect_module_files(module_path, module_path.parent, set(), module_files, errors)

    def require_eq(src_path: pathlib.Path, label: str, actual: str | None, key: str) -> None:
        expected = versions.get(key)
        if not expected:
            errors.append(f"{versions_path}: missing expected constant {key}")
            return
        if actual != expected:
            errors.append(
                f"{src_path}: {label} has version {actual!r}, expected {key}={expected!r} "
                f"from {versions_path}"
            )

    ktlint_ver = versions.get("KTLINT_VERSION", "")
    ktlint_url_fragment = f"ktlint-cli/{ktlint_ver}/ktlint-cli-{ktlint_ver}-all.jar"
    if ktlint_ver and not any(ktlint_url_fragment in src for _, src, _ in module_files):
        errors.append(
            f"{module_path}: ktlint_cli_all URL does not match KTLINT_VERSION={ktlint_ver!r} "
            f"from {versions_path}"
        )

    grpc_ver = versions.get("GRPC_VERSION", "")
    found_grpc_java_ver = False

    artifact_checks = {
        "com.android.tools.build:apksig": "AGP_VERSION",
        "com.android.tools.build:builder": "AGP_VERSION",
        "com.android.tools.build:gradle": "AGP_VERSION",
        "com.google.dagger:hilt-android": "HILT_VERSION",
        "com.google.dagger:hilt-android-gradle-plugin": "HILT_VERSION",
        "com.google.dagger:hilt-compiler": "HILT_VERSION",
        "com.google.devtools.ksp:symbol-processing-aa-embeddable": "KSP_VERSION",
        "com.google.devtools.ksp:symbol-processing-api": "KSP_VERSION",
        "com.google.devtools.ksp:symbol-processing-common-deps": "KSP_VERSION",
        "io.grpc:grpc-api": "GRPC_VERSION",
        "io.grpc:grpc-kotlin-stub": "GRPC_KOTLIN_VERSION",
        "io.grpc:grpc-okhttp": "GRPC_VERSION",
        "io.grpc:grpc-protobuf": "GRPC_VERSION",
        "io.grpc:grpc-stub": "GRPC_VERSION",
        "net.java.dev.jna:jna": "JNA_VERSION",
        "net.java.dev.jna:jna-platform": "JNA_VERSION",
        "org.jetbrains.kotlin:kotlin-bom": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-metadata-jvm": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-parcelize-runtime": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-reflect": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-stdlib": "KOTLIN_VERSION",
        "org.jetbrains.kotlin:kotlin-test-junit": "KOTLIN_VERSION",
    }

    for src_path, _src, tree in module_files:
        for stmt in tree.body:
            if (
                isinstance(stmt, ast.Assign)
                and len(stmt.targets) == 1
                and isinstance(stmt.targets[0], ast.Name)
                and stmt.targets[0].id == "_GRPC_JAVA_VER"
                and isinstance(stmt.value, ast.Constant)
                and isinstance(stmt.value.value, str)
            ):
                found_grpc_java_ver = True
                require_eq(src_path, "_GRPC_JAVA_VER", stmt.value.value, "GRPC_VERSION")

        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            if isinstance(node.func, ast.Attribute):
                if node.func.attr == "kotlinc_version":
                    require_eq(
                        src_path,
                        "kt_ext.kotlinc_version",
                        _str_arg(node, -1, "version"),
                        "KOTLIN_VERSION",
                    )
                elif node.func.attr == "artifact":
                    group = _str_arg(node, -1, "group")
                    artifact = _str_arg(node, -1, "artifact")
                    if group == "io.grpc" and artifact == "protoc-gen-grpc-kotlin":
                        require_eq(
                            src_path,
                            "maven.artifact(io.grpc:protoc-gen-grpc-kotlin)",
                            _str_arg(node, -1, "version"),
                            "GRPC_KOTLIN_VERSION",
                        )
                    elif group == "net.java.dev.jna" and artifact == "jna":
                        require_eq(
                            src_path,
                            "maven.artifact(net.java.dev.jna:jna)",
                            _str_arg(node, -1, "version"),
                            "JNA_VERSION",
                        )
                elif node.func.attr == "install":
                    for kw in node.keywords:
                        if kw.arg not in ("artifacts", "boms") or not isinstance(
                            kw.value, ast.List
                        ):
                            continue
                        for elt in kw.value.elts:
                            if not isinstance(elt, ast.Constant) or not isinstance(elt.value, str):
                                continue
                            parts = elt.value.split(":")
                            if len(parts) < 3:
                                continue
                            coord = f"{parts[0]}:{parts[1]}"
                            key = artifact_checks.get(coord)
                            if key:
                                require_eq(src_path, f"maven {coord}", parts[2], key)

    if grpc_ver and not found_grpc_java_ver:
        errors.append(f"{module_path}: missing _GRPC_JAVA_VER matching GRPC_VERSION={grpc_ver!r}")


def main() -> None:
    module_path = pathlib.Path(sys.argv[1])
    errors: list[str] = []

    python_versions: set[str] = set()
    module_files = _check_module_file(
        module_path, module_path.parent, set(), python_versions, errors
    )
    if len(python_versions) > 1:
        errors.append(
            f"{module_path}: multiple host CPython toolchain versions declared: {sorted(python_versions)}"
        )

    if len(sys.argv) > 2:
        lock_path = pathlib.Path(sys.argv[2])
        if lock_path.is_file():
            lock_data = json.loads(lock_path.read_text(encoding="utf-8"))
            registry_urls = list(lock_data.get("registryFileHashes", {}).keys())
            ext_keys = list(lock_data.get("moduleExtensions", {}).keys())
            for mod in BANNED_MODULES:
                has_source = any(
                    f"/modules/{mod}/" in url and url.endswith("/source.json")
                    for url in registry_urls
                )
                has_ext = any(
                    key.startswith(f"@@{mod}+//") or key.startswith(f"@{mod}//") for key in ext_keys
                )
                if has_source or has_ext:
                    errors.append(f"MODULE.bazel.lock materializes banned duplicate module: {mod}")

    if len(sys.argv) > 3:
        _check_uv_lock(pathlib.Path(sys.argv[3]), errors)

    if len(sys.argv) > 4:
        cargo_lock = pathlib.Path(sys.argv[4]).read_text(encoding="utf-8")
        if 'name = "protoc-bin-vendored"' in cargo_lock:
            errors.append(
                "Cargo.lock must not contain protoc-bin-vendored (use @protobuf//:protoc instead)"
            )

    if len(sys.argv) > 5:
        _check_android_versions_sync(module_path, pathlib.Path(sys.argv[5]), errors, module_files)

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
