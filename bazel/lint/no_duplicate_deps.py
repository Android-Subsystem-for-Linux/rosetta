"""Guardrail preventing duplicate external toolchains and libraries in Bazel."""

import json
import pathlib
import sys

BANNED_MODULES = (
    "toolchains_llvm",
    "llvm-project",
    "rules_foreign_cc",
    "rules_android_ndk",
    "rules_rust_bindgen",
    "vulkan_headers",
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


def main():
    module_bazel = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
    errors = []

    for mod in BANNED_MODULES:
        if f'name = "{mod}"' in module_bazel:
            errors.append(f"MODULE.bazel declares banned duplicate module: {mod}")

    for snippet in BANNED_MODULE_SNIPPETS:
        if snippet in module_bazel:
            errors.append(f"MODULE.bazel contains banned snippet (reuse NDK Python instead): {snippet}")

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
                has_ext = any(key.startswith(f"@@{mod}+//") or key.startswith(f"@{mod}//") for key in ext_keys)
                if has_source or has_ext:
                    errors.append(f"MODULE.bazel.lock materializes banned duplicate module: {mod}")

    if len(sys.argv) > 3:
        pkg_json = pathlib.Path(sys.argv[3]).read_text(encoding="utf-8")
        if '"@bufbuild/buf"' in pkg_json:
            errors.append("host/devtools/package.json must not declare @bufbuild/buf (use //bazel/toolchains/buf instead)")

    if len(sys.argv) > 4:
        pnpm_lock = pathlib.Path(sys.argv[4]).read_text(encoding="utf-8")
        if "@bufbuild/buf@" in pnpm_lock:
            errors.append("host/devtools/pnpm-lock.yaml must not contain @bufbuild/buf")

    if len(sys.argv) > 5:
        cargo_lock = pathlib.Path(sys.argv[5]).read_text(encoding="utf-8")
        if 'name = "protoc-bin-vendored"' in cargo_lock:
            errors.append("Cargo.lock must not contain protoc-bin-vendored (use @protobuf//:protoc instead)")

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
