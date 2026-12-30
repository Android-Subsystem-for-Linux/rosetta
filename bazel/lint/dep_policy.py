"""Dependency-policy and single-source checks for Bzlmod, uv.lock, and Cargo.lock."""

from __future__ import annotations

import ast
import json
import pathlib
import re
import tomllib
from collections import deque

BANNED_MODULES = (
    "toolchains_llvm",
    "llvm-project",
    "rules_foreign_cc",
    "rules_android_ndk",
    "rules_rust_bindgen",
    "vulkan_headers",
    "cmake",
    "ninja",
    "make",
    "meson",
    "pkgconf",
)

PYTHON_EXTENSION = "@rules_python//python/extensions:python.bzl"
PIP_EXTENSION = "@rules_python//python/extensions:pip.bzl"
ESBUILD_EXTENSION = "@aspect_rules_esbuild//esbuild:extensions.bzl"

COSMO_PYPI_HUB = "cosmo_pypi"
COSMO_PURE_PLATFORM = "cosmo_pure"

_PNPM_ESBUILD_ENTRY_RE = re.compile(r"^\s*'?esbuild@([^':\s()]+)'?:")

# Duplicate native toolchain packages prohibited in uv.lock (use @protobuf//:protoc instead).
BANNED_DUPLICATE_PYTHON_PACKAGES = frozenset(
    {
        "buf",
        "bufbuild",
        "mypy-protobuf",
        "protoc",
        "protoc-bin-vendored",
        "protoc-wheel-0",
    }
)

# Policy ban: keep a single Python gRPC stack (grpclib) instead of pulling in C-extension grpcio.
DISALLOWED_POLICY_PYTHON_PACKAGES = frozenset(
    {
        "grpcio",
        "grpcio-tools",
    }
)

BANNED_CARGO_PACKAGES = (
    ("protoc-bin-vendored", "use @protobuf//:protoc instead"),
    ("buf", "use Bazel-managed protobuf tooling instead"),
    ("cmake", "use Bazel-native C/C++ builds instead of vendored Cargo cmake crate"),
)


def _fmt_violation(code: str, subject: str, detail: str) -> str:
    return f"[{code}] {subject}: {detail}"


def _norm_py_name(name: str) -> str:
    return name.lower().replace("_", "-").replace(".", "-")


def _is_local_source(source: object) -> bool:
    return isinstance(source, dict) and any(
        k in source for k in ("virtual", "editable", "directory")
    )


def _extract_dep_names(entries: object) -> list[str]:
    if not isinstance(entries, list):
        return []
    return [
        _norm_py_name(str(dep["name"]))
        for dep in entries
        if isinstance(dep, dict) and dep.get("name")
    ]


def _str_list_arg(call: ast.Call, kw: str) -> frozenset[str]:
    for keyword in call.keywords:
        if keyword.arg == kw and isinstance(keyword.value, (ast.List, ast.Tuple)):
            return frozenset(
                elt.value
                for elt in keyword.value.elts
                if isinstance(elt, ast.Constant) and isinstance(elt.value, str)
            )
    return frozenset()


def _bool_arg(call: ast.Call, kw: str) -> bool | None:
    for keyword in call.keywords:
        if keyword.arg == kw:
            if isinstance(keyword.value, ast.Constant) and isinstance(keyword.value.value, bool):
                return keyword.value.value
            return None
    return None


def check_cosmo_pypi_policy(
    module_files: list[tuple[pathlib.Path, str, ast.Module]],
    errors: list[str],
) -> None:
    found_pure_platform = False
    found_cosmo_hub = False
    for mod_path, _source, tree in module_files:
        pip_ext_vars = {
            target.id
            for node in ast.walk(tree)
            if isinstance(node, ast.Assign)
            and isinstance(node.value, ast.Call)
            and isinstance(node.value.func, ast.Name)
            and node.value.func.id == "use_extension"
            and str_arg(node.value, 0, "extension_bzl_file") == PIP_EXTENSION
            for target in node.targets
            if isinstance(target, ast.Name)
        }
        for node in ast.walk(tree):
            if not (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name)
                and node.func.value.id in pip_ext_vars
            ):
                continue
            if node.func.attr == "default" and str_arg(node, -1, "platform") == COSMO_PURE_PLATFORM:
                found_pure_platform = True
                abi_tags = _str_list_arg(node, "whl_abi_tags")
                plat_tags = _str_list_arg(node, "whl_platform_tags")
                if abi_tags != frozenset({"none"}) or plat_tags != frozenset({"any"}):
                    errors.append(
                        _fmt_violation(
                            "DEP_COSMO_PURE_PLATFORM_POLICY",
                            COSMO_PURE_PLATFORM,
                            f"{mod_path}:{node.lineno}: requires whl_abi_tags=['none'] and "
                            f"whl_platform_tags=['any'], got abi={sorted(abi_tags)}, "
                            f"platform={sorted(plat_tags)}",
                        )
                    )
            elif node.func.attr == "parse" and str_arg(node, -1, "hub_name") == COSMO_PYPI_HUB:
                found_cosmo_hub = True
                target_plats = _str_list_arg(node, "target_platforms")
                download_only = _bool_arg(node, "download_only")
                if target_plats != frozenset({COSMO_PURE_PLATFORM}) or download_only is not True:
                    errors.append(
                        _fmt_violation(
                            "DEP_COSMO_PYPI_POLICY",
                            COSMO_PYPI_HUB,
                            f"{mod_path}:{node.lineno}: requires target_platforms=['{COSMO_PURE_PLATFORM}'] "
                            f"and download_only=True, got target_platforms={sorted(target_plats)}, "
                            f"download_only={download_only!r}",
                        )
                    )
    if not found_pure_platform:
        errors.append(
            _fmt_violation(
                "DEP_COSMO_PURE_PLATFORM_POLICY",
                COSMO_PURE_PLATFORM,
                "missing pip.default(platform='cosmo_pure', whl_abi_tags=['none'], whl_platform_tags=['any'])",
            )
        )
    if not found_cosmo_hub:
        errors.append(
            _fmt_violation(
                "DEP_COSMO_PYPI_POLICY",
                COSMO_PYPI_HUB,
                "missing pip.parse(hub_name='cosmo_pypi', target_platforms=['cosmo_pure'], download_only=True)",
            )
        )


def _check_pure_python_closure(
    lock_path: pathlib.Path,
    by_name: dict[str, list[dict[str, object]]],
    local_pkgs: list[dict[str, object]],
    pure_python_members: frozenset[str],
    pure_python_dev_groups: frozenset[str],
    errors: list[str],
) -> None:
    norm_members = frozenset(_norm_py_name(m) for m in pure_python_members)
    norm_dev_groups = frozenset(_norm_py_name(g) for g in pure_python_dev_groups)
    queue: deque[str] = deque()
    for local_pkg in local_pkgs:
        local_name = _norm_py_name(str(local_pkg.get("name", "")))
        if local_name in norm_members:
            queue.extend(_extract_dep_names(local_pkg.get("dependencies")))
        dev_deps = local_pkg.get("dev-dependencies")
        if isinstance(dev_deps, dict):
            for group_name, group_entries in dev_deps.items():
                if _norm_py_name(str(group_name)) in norm_dev_groups:
                    queue.extend(_extract_dep_names(group_entries))

    seen: set[str] = set()
    while queue:
        cur = queue.popleft()
        if cur in seen:
            continue
        seen.add(cur)
        pkgs = by_name.get(cur)
        if not pkgs:
            errors.append(
                _fmt_violation(
                    "DEP_MISSING_FROM_UV_LOCK",
                    str(lock_path),
                    f"dependency '{cur}' missing from lockfile",
                )
            )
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
                    u.endswith(("-py3-none-any.whl", "-py2.py3-none-any.whl")) for u in wheel_urls
                ):
                    ver = pkg.get("version")
                    label = f"{cur}=={ver}" if ver else cur
                    errors.append(
                        _fmt_violation(
                            "DEP_NON_PURE_PYTHON_WHEEL",
                            label,
                            f"{lock_path}: pure-python closure package has no py3-none-any.whl",
                        )
                    )
            for nxt in _extract_dep_names(pkg.get("dependencies")):
                if nxt not in seen:
                    queue.append(nxt)


def check_uv_lock(
    lock_path: pathlib.Path,
    errors: list[str],
    pure_python_members: frozenset[str] = frozenset(),
    pure_python_dev_groups: frozenset[str] = frozenset(),
) -> None:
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
        if norm in BANNED_DUPLICATE_PYTHON_PACKAGES:
            errors.append(
                _fmt_violation(
                    "DEP_BANNED_PYTHON_PKG",
                    raw_name,
                    f"{lock_path}: contains duplicate protobuf/buf toolchain package",
                )
            )
        elif norm in DISALLOWED_POLICY_PYTHON_PACKAGES:
            errors.append(
                _fmt_violation(
                    "DEP_DISALLOWED_PYTHON_PKG",
                    raw_name,
                    f"{lock_path}: contains disallowed Python gRPC package "
                    "(policy: use pure-Python grpclib)",
                )
            )
        if _is_local_source(pkg.get("source")):
            local_pkgs.append(pkg)

    if not local_pkgs:
        errors.append(
            _fmt_violation(
                "DEP_MISSING_LOCAL_UV_PKG",
                str(lock_path),
                "missing virtual/editable workspace packages",
            )
        )
        return

    if pure_python_members or pure_python_dev_groups:
        _check_pure_python_closure(
            lock_path,
            by_name,
            local_pkgs,
            pure_python_members,
            pure_python_dev_groups,
            errors,
        )


def check_cargo_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    for pkg in data.get("package", []):
        if not isinstance(pkg, dict):
            continue
        name = str(pkg.get("name", ""))
        for banned, reason in BANNED_CARGO_PACKAGES:
            if name == banned:
                errors.append(
                    _fmt_violation(
                        "DEP_BANNED_CARGO_PKG",
                        banned,
                        f"{lock_path}: must not contain '{banned}' ({reason})",
                    )
                )


def str_arg(call: ast.Call, pos: int, kw: str) -> str | None:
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


def collect_module_files(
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
            label = str_arg(node, 0, "label")
            if not label:
                errors.append(f"{path}:{node.lineno}: include() requires a string label")
                continue
            inc_path = _resolve_include_label(root_dir, label)
            if inc_path is None or not inc_path.is_file():
                errors.append(f"{path}:{node.lineno}: cannot read included module file '{label}'")
                continue
            collect_module_files(inc_path, root_dir, visited, out, errors)


def check_module_file(
    path: pathlib.Path,
    root_dir: pathlib.Path,
    visited: set[pathlib.Path],
    python_versions: set[str],
    errors: list[str],
) -> list[tuple[pathlib.Path, str, ast.Module]]:
    module_files: list[tuple[pathlib.Path, str, ast.Module]] = []
    collect_module_files(path, root_dir, visited, module_files, errors)

    for mod_path, _source, tree in module_files:
        py_ext_vars = {
            target.id
            for node in ast.walk(tree)
            if isinstance(node, ast.Assign)
            and isinstance(node.value, ast.Call)
            and isinstance(node.value.func, ast.Name)
            and node.value.func.id == "use_extension"
            and str_arg(node.value, 0, "extension_bzl_file") == PYTHON_EXTENSION
            for target in node.targets
            if isinstance(target, ast.Name)
        }
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            if isinstance(node.func, ast.Name):
                fname = node.func.id
                if fname == "bazel_dep":
                    mod = str_arg(node, 0, "name")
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
                    mod = str_arg(node, 0, "module_name")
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
                ver = str_arg(node, 0, "python_version")
                if ver:
                    python_versions.add(ver)

    return module_files


def check_module_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
    if not lock_path.is_file():
        return
    lock_data = json.loads(lock_path.read_text(encoding="utf-8"))
    registry_urls = list(lock_data.get("registryFileHashes", {}).keys())
    ext_keys = list(lock_data.get("moduleExtensions", {}).keys())
    for mod in BANNED_MODULES:
        has_source = any(
            f"/modules/{mod}/" in url and url.endswith("/source.json") for url in registry_urls
        )
        has_ext = any(key.startswith((f"@@{mod}+//", f"@{mod}//")) for key in ext_keys)
        if has_source or has_ext:
            errors.append(f"MODULE.bazel.lock materializes banned duplicate module: {mod}")


def _parse_maven_artifacts(lock_path: pathlib.Path) -> dict[str, list[tuple[str, str]]]:
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    artifacts: dict[str, list[tuple[str, str]]] = {}
    for entry in data.get("artifacts", []):
        coord = str(entry[0] if isinstance(entry, list) else entry)
        if "@" in coord:
            coord_no_pkg, packaging = coord.rsplit("@", 1)
        else:
            coord_no_pkg, packaging = coord, "jar"
        parts = coord_no_pkg.split(":")
        if len(parts) < 3:
            continue
        ga = f"{parts[0]}:{parts[1]}"
        version = parts[-1]
        artifacts.setdefault(ga, []).append((version, packaging))
    return artifacts


def _base_maven_version(version: str) -> tuple[str, str]:
    for suffix in ("-android", "-jre"):
        if version.endswith(suffix):
            return version[: -len(suffix)], suffix
    return version, ""


def _maven_variants_compatible(
    left: list[tuple[str, str]],
    right: list[tuple[str, str]],
) -> bool:
    left_versions = sorted({v for v, _ in left})
    right_versions = sorted({v for v, _ in right})
    if left_versions == right_versions:
        # Exact same version (allowing explicit @aar vs jar packaging variant).
        return True
    if len(left_versions) == 1 and len(right_versions) == 1:
        l_base, l_flavor = _base_maven_version(left_versions[0])
        r_base, r_flavor = _base_maven_version(right_versions[0])
        if l_base == r_base and {l_flavor, r_flavor} == {"-android", "-jre"}:
            return True
    return False


def check_maven_overlap(
    android_lock_path: pathlib.Path,
    build_tools_lock_path: pathlib.Path,
    errors: list[str],
) -> None:
    android_map = _parse_maven_artifacts(android_lock_path)
    build_tools_map = _parse_maven_artifacts(build_tools_lock_path)
    for ga in sorted(set(android_map) & set(build_tools_map)):
        left = android_map[ga]
        right = build_tools_map[ga]
        if not _maven_variants_compatible(left, right):
            errors.append(
                _fmt_violation(
                    "DEP_MAVEN_VERSION_DRIFT",
                    ga,
                    f"{android_lock_path.name}={sorted({v for v, _ in left})} vs "
                    f"{build_tools_lock_path.name}={sorted({v for v, _ in right})}",
                )
            )


def _extract_esbuild_toolchain_versions(
    module_files: list[tuple[pathlib.Path, str, ast.Module]],
) -> set[str]:
    versions: set[str] = set()
    for _path, _source, tree in module_files:
        esbuild_vars = {
            target.id
            for node in ast.walk(tree)
            if isinstance(node, ast.Assign)
            and isinstance(node.value, ast.Call)
            and isinstance(node.value.func, ast.Name)
            and node.value.func.id == "use_extension"
            and str_arg(node.value, 0, "extension_bzl_file") == ESBUILD_EXTENSION
            for target in node.targets
            if isinstance(target, ast.Name)
        }
        for node in ast.walk(tree):
            if (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and node.func.attr == "toolchain"
                and isinstance(node.func.value, ast.Name)
                and node.func.value.id in esbuild_vars
            ):
                ver = str_arg(node, -1, "esbuild_version")
                if ver:
                    versions.add(ver)
    return versions


def check_pnpm_esbuild_sync(
    module_files: list[tuple[pathlib.Path, str, ast.Module]],
    pnpm_lock_path: pathlib.Path,
    errors: list[str],
) -> None:
    expected = _extract_esbuild_toolchain_versions(module_files)
    if not expected:
        return
    if len(expected) > 1:
        errors.append(
            _fmt_violation(
                "DEP_MULTIPLE_ESBUILD_VERSIONS",
                "esbuild",
                f"multiple esbuild_version values declared across MODULE files: {sorted(expected)}",
            )
        )
        return
    expected_ver = next(iter(expected))
    found = sorted(
        {
            match.group(1)
            for match in _PNPM_ESBUILD_ENTRY_RE.finditer(pnpm_lock_path.read_text(encoding="utf-8"))
        }
    )
    drifted = [ver for ver in found if ver != expected_ver]
    if drifted:
        errors.append(
            _fmt_violation(
                "DEP_PNPM_ESBUILD_DRIFT",
                str(pnpm_lock_path),
                f"esbuild version(s) {drifted} drift from "
                f"MODULE.bazel esbuild_version={expected_ver!r}",
            )
        )
