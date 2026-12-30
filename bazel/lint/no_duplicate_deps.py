"""CLI entry point guarding external dependency single-source and policy invariants."""

from __future__ import annotations

import argparse
import pathlib
import sys

from bazel.lint import android_versions_sync, dep_policy


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(
        description="Guard external dependency single-source and policy invariants."
    )
    parser.add_argument(
        "--pure-python-member",
        action="append",
        default=[],
        help="Workspace member whose transitive uv.lock closure must provide pure-Python wheels.",
    )
    parser.add_argument(
        "--pure-python-dev-group",
        action="append",
        default=[],
        help="Workspace dev dependency group whose transitive uv.lock closure must provide pure-Python wheels.",
    )
    parser.add_argument(
        "--qodana-dockerfile",
        type=pathlib.Path,
        default=None,
        help=(
            "Optional RBE Qodana Dockerfile whose QODANA_URL/QODANA_SHA256 must match "
            "android_versions.bzl and MODULE.bazel.lock."
        ),
    )
    parser.add_argument("paths", nargs="+")
    args = parser.parse_args(argv)
    paths: list[str] = args.paths

    module_path = pathlib.Path(paths[0])
    errors: list[str] = []

    python_versions: set[str] = set()
    module_files = dep_policy.check_module_file(
        module_path, module_path.parent, set(), python_versions, errors
    )
    if len(python_versions) > 1:
        errors.append(
            f"{module_path}: multiple host CPython toolchain versions declared: {sorted(python_versions)}"
        )

    if len(paths) > 1:
        dep_policy.check_module_lock(pathlib.Path(paths[1]), errors)

    if len(paths) > 2:
        dep_policy.check_cosmo_pypi_policy(module_files, errors)
        dep_policy.check_uv_lock(
            pathlib.Path(paths[2]),
            errors,
            pure_python_members=frozenset(args.pure_python_member),
            pure_python_dev_groups=frozenset(args.pure_python_dev_group),
        )

    if len(paths) > 3:
        dep_policy.check_cargo_lock(pathlib.Path(paths[3]), errors)

    if len(paths) > 4:
        android_versions_sync.check_android_versions_sync(
            module_path,
            pathlib.Path(paths[4]),
            errors,
            module_files,
            qodana_dockerfile=args.qodana_dockerfile,
            lock_path=pathlib.Path(paths[1]) if len(paths) > 1 else None,
        )

    if len(paths) > 6:
        dep_policy.check_maven_overlap(
            pathlib.Path(paths[5]),
            pathlib.Path(paths[6]),
            errors,
        )

    if len(paths) > 7:
        dep_policy.check_pnpm_esbuild_sync(module_files, pathlib.Path(paths[7]), errors)

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        sys.exit(1)

    print("OK: zero duplicate external dependencies detected.")


if __name__ == "__main__":
    main()
