"""CLI entry point guarding external dependency single-source and policy invariants."""

from __future__ import annotations

import pathlib
import sys

from bazel.lint import android_versions_sync, dep_policy


def main() -> None:
    module_path = pathlib.Path(sys.argv[1])
    errors: list[str] = []

    python_versions: set[str] = set()
    module_files = dep_policy.check_module_file(
        module_path, module_path.parent, set(), python_versions, errors
    )
    if len(python_versions) > 1:
        errors.append(
            f"{module_path}: multiple host CPython toolchain versions declared: {sorted(python_versions)}"
        )

    if len(sys.argv) > 2:
        dep_policy.check_module_lock(pathlib.Path(sys.argv[2]), errors)

    if len(sys.argv) > 3:
        pure_members, pure_dev_groups = dep_policy.extract_uv_lock_policy(module_files)
        dep_policy.check_uv_lock(
            pathlib.Path(sys.argv[3]),
            errors,
            pure_python_members=pure_members,
            pure_python_dev_groups=pure_dev_groups,
        )

    if len(sys.argv) > 4:
        dep_policy.check_cargo_lock(pathlib.Path(sys.argv[4]), errors)

    if len(sys.argv) > 5:
        android_versions_sync.check_android_versions_sync(
            module_path, pathlib.Path(sys.argv[5]), errors, module_files
        )

    if len(sys.argv) > 7:
        dep_policy.check_maven_overlap(
            pathlib.Path(sys.argv[6]),
            pathlib.Path(sys.argv[7]),
            errors,
        )

    if len(sys.argv) > 8:
        dep_policy.check_pnpm_esbuild_sync(module_files, pathlib.Path(sys.argv[8]), errors)

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
