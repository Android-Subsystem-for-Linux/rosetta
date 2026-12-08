"""Guardrail preventing duplicate external toolchains and libraries in Bazel."""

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

BANNED_MODULE_SNIPPETS = (
    'use_extension("@rules_python//python/extensions:python.bzl"',
    "python.toolchain(",
)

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


def main() -> None:
    module_bazel = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
    errors: list[str] = []

    for mod in BANNED_MODULES:
        if f'name = "{mod}"' in module_bazel:
            errors.append(f"MODULE.bazel declares banned duplicate module: {mod}")

    for snippet in BANNED_MODULE_SNIPPETS:
        if snippet in module_bazel:
            errors.append(
                f"MODULE.bazel contains banned snippet (reuse NDK Python instead): {snippet}"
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
                    key.startswith(f"@@{mod}+//") or key.startswith(f"@{mod}//")
                    for key in ext_keys
                )
                if has_source or has_ext:
                    errors.append(f"MODULE.bazel.lock materializes banned duplicate module: {mod}")

    if len(sys.argv) > 3:
        _check_uv_lock(pathlib.Path(sys.argv[3]), errors)

    if len(sys.argv) > 4:
        cargo_lock = pathlib.Path(sys.argv[4]).read_text(encoding="utf-8")
        banned_crates = (
            ("protoc-bin-vendored", "use @protobuf//:protoc instead"),
            ("libmimalloc-sys", "use @mimalloc//:libmimalloc.so via //framework/mimalloc instead"),
            ("oboe-sys", "use @oboe_rs submodule (3rdparty/oboe-rs) instead"),
        )
        for crate_name, reason in banned_crates:
            if f'name = "{crate_name}"' in cargo_lock:
                errors.append(f"Cargo.lock must not contain {crate_name} ({reason})")

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
