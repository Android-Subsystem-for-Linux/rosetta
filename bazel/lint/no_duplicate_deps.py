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

BANNED_PYTHON_EXTENSION = "@rules_python//python/extensions:python.bzl"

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


def _check_uv_lock(lock_path: pathlib.Path, errors: list[str]) -> None:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    packages = data.get("package", [])
    by_name: dict[str, dict[str, object]] = {}
    root_pkg: dict[str, object] | None = None

    for pkg in packages:
        if not isinstance(pkg, dict):
            continue
        raw_name = str(pkg.get("name", ""))
        norm = _norm_py_name(raw_name)
        by_name[norm] = pkg
        if norm in BANNED_PYTHON_PACKAGES:
            errors.append(
                f"{lock_path}: contains banned duplicate protobuf/buf package '{raw_name}'"
            )
        source = pkg.get("source")
        if isinstance(source, dict) and ("virtual" in source or "editable" in source):
            root_pkg = pkg

    if root_pkg is None:
        errors.append(f"{lock_path}: missing virtual root package")
        return

    # Walk runtime dependency closure and forbid any runtime package without a pure-Python wheel.
    runtime_queue = [
        _norm_py_name(str(dep.get("name", "")))
        for dep in root_pkg.get("dependencies", [])
        if isinstance(dep, dict) and dep.get("name")
    ]
    runtime_seen: set[str] = set()
    while runtime_queue:
        cur = runtime_queue.pop(0)
        if cur in runtime_seen:
            continue
        runtime_seen.add(cur)
        pkg = by_name.get(cur)
        if pkg is None:
            errors.append(f"{lock_path}: runtime dependency '{cur}' missing from lockfile")
            continue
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
            errors.append(
                f"{lock_path}: runtime package '{cur}' has no pure-Python py3-none-any.whl"
            )
        for dep in pkg.get("dependencies", []):
            if isinstance(dep, dict) and dep.get("name"):
                nxt = _norm_py_name(str(dep["name"]))
                if nxt not in runtime_seen:
                    runtime_queue.append(nxt)


def _str_arg(call: ast.Call, pos: int, kw: str) -> str | None:
    for keyword in call.keywords:
        if keyword.arg == kw:
            if isinstance(keyword.value, ast.Constant) and isinstance(keyword.value.value, str):
                return keyword.value.value
            return None
    if pos < len(call.args):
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


def _check_module_file(
    path: pathlib.Path,
    root_dir: pathlib.Path,
    visited: set[pathlib.Path],
    errors: list[str],
) -> None:
    key = path.resolve()
    if key in visited:
        return
    visited.add(key)

    source = path.read_text(encoding="utf-8")
    tree = ast.parse(source, filename=str(path))
    banned_py_ext_vars: set[str] = {"python"}

    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call):
            if (
                isinstance(node.value.func, ast.Name)
                and node.value.func.id == "use_extension"
                and _str_arg(node.value, 0, "extension_bzl_file") == BANNED_PYTHON_EXTENSION
            ):
                for target in node.targets:
                    if isinstance(target, ast.Name):
                        banned_py_ext_vars.add(target.id)

    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        if isinstance(node.func, ast.Name):
            fname = node.func.id
            if fname == "include":
                label = _str_arg(node, 0, "label")
                if not label:
                    errors.append(f"{path}:{node.lineno}: include() requires a string label")
                    continue
                inc_path = _resolve_include_label(root_dir, label)
                if inc_path is None or not inc_path.is_file():
                    errors.append(f"{path}:{node.lineno}: cannot read included module file '{label}'")
                    continue
                _check_module_file(inc_path, root_dir, visited, errors)
            elif fname == "bazel_dep":
                mod = _str_arg(node, 0, "name")
                if mod in BANNED_MODULES:
                    errors.append(f"{path}:{node.lineno}: declares banned duplicate module: {mod}")
            elif fname in (
                "single_version_override",
                "git_override",
                "archive_override",
                "local_path_override",
            ):
                mod = _str_arg(node, 0, "module_name")
                if mod in BANNED_MODULES:
                    errors.append(f"{path}:{node.lineno}: overrides banned duplicate module: {mod}")
            elif fname == "use_extension":
                bzl = _str_arg(node, 0, "extension_bzl_file")
                if bzl == BANNED_PYTHON_EXTENSION:
                    errors.append(
                        f"{path}:{node.lineno}: uses banned rules_python python.bzl extension "
                        "(reuse NDK Python instead)"
                    )
        elif (
            isinstance(node.func, ast.Attribute)
            and node.func.attr == "toolchain"
            and isinstance(node.func.value, ast.Name)
            and node.func.value.id in banned_py_ext_vars
        ):
            errors.append(
                f"{path}:{node.lineno}: invokes banned {node.func.value.id}.toolchain(...) "
                "(reuse NDK Python instead)"
            )


def main() -> None:
    module_path = pathlib.Path(sys.argv[1])
    errors: list[str] = []

    _check_module_file(module_path, module_path.parent, set(), errors)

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
                    key.startswith(f"@@{mod}+//") or key.startswith(f"@{mod}//")
                    for key in ext_keys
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

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
