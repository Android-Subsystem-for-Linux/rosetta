"""Dependency-policy and single-source checks for Bzlmod, uv.lock, and Cargo.lock."""

from __future__ import annotations

import ast
import json
import pathlib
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

# Only cosmo-python distribution closures (devtools Fat APE + pure-Python pytest group) require
# py3-none-any wheels; host CPython dev/build tools such as mypy may use native platform wheels.
COSMO_PURE_PYTHON_MEMBERS = frozenset({"asl-devtools-common", "devtools-cli"})
COSMO_PURE_PYTHON_DEV_GROUPS = frozenset({"test"})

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


def _check_cosmo_pure_python_closure(
    lock_path: pathlib.Path,
    by_name: dict[str, list[dict[str, object]]],
    local_pkgs: list[dict[str, object]],
    errors: list[str],
) -> None:
    queue: deque[str] = deque()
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
        cur = queue.popleft()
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
                    u.endswith(("-py3-none-any.whl", "-py2.py3-none-any.whl")) for u in wheel_urls
                ):
                    ver = pkg.get("version")
                    label = f"{cur}=={ver}" if ver else cur
                    errors.append(
                        f"{lock_path}: cosmo-python closure package '{label}' has no pure-Python py3-none-any.whl"
                    )
            for nxt in _extract_dep_names(pkg.get("dependencies")):
                if nxt not in seen:
                    queue.append(nxt)


def check_uv_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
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
                f"{lock_path}: contains duplicate protobuf/buf toolchain package '{raw_name}'"
            )
        elif norm in DISALLOWED_POLICY_PYTHON_PACKAGES:
            errors.append(
                f"{lock_path}: contains disallowed Python gRPC package '{raw_name}' (policy: use pure-Python grpclib)"
            )
        if _is_local_source(pkg.get("source")):
            local_pkgs.append(pkg)

    if not local_pkgs:
        errors.append(f"{lock_path}: missing virtual/editable workspace packages")
        return

    _check_cosmo_pure_python_closure(lock_path, by_name, local_pkgs, errors)


def check_cargo_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    for pkg in data.get("package", []):
        if not isinstance(pkg, dict):
            continue
        name = str(pkg.get("name", ""))
        for banned, reason in BANNED_CARGO_PACKAGES:
            if name == banned:
                errors.append(f"{lock_path}: must not contain '{banned}' ({reason})")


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
