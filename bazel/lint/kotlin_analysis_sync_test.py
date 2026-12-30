#!/usr/bin/env python3
"""Verifies checked-in Kotlin analysis and sharded ktlint inventories match workspace BUILD files."""

from __future__ import annotations

import argparse
import ast
import json
import sys
from pathlib import Path


def _call_name_kw(call: ast.Call) -> str | None:
    for kw in call.keywords:
        if (
            kw.arg == "name"
            and isinstance(kw.value, ast.Constant)
            and isinstance(kw.value.value, str)
        ):
            return kw.value.value
    return None


def _collect_expected_targets(
    manifest_path: Path,
) -> tuple[list[str], set[str], set[str], list[str]]:
    manifest: dict[str, str] = json.loads(manifest_path.read_text(encoding="utf-8"))
    repo_dir = manifest_path.parent
    analysis_targets: set[str] = set()
    kt_srcs_targets: set[str] = set()
    build_pkgs: set[str] = set()
    stray_ktlint_tests: list[str] = []

    for staged, rel in manifest.items():
        if rel.startswith("3rdparty/"):
            continue
        basename = rel.rsplit("/", 1)[-1]
        if basename not in ("BUILD", "BUILD.bazel"):
            continue
        pkg = rel.rsplit("/", 1)[0] if "/" in rel else ""
        build_pkgs.add(pkg)
        tree = ast.parse((repo_dir / staged).read_text(encoding="utf-8"), filename=rel)
        for stmt in tree.body:
            if not (isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call)):
                continue
            call = stmt.value
            if not isinstance(call.func, ast.Name):
                continue
            fn = call.func.id
            name = _call_name_kw(call)
            if not name:
                continue
            if fn == "kotlin_analysis_target":
                analysis_targets.add(f"//{pkg}:{name}")
            elif fn == "kt_android_module":
                analysis_targets.add(f"//{pkg}:{name}_kotlin_analysis")
                kt_srcs_targets.add(f"//{pkg}:kt_srcs")
            elif fn == "filegroup" and name == "kt_srcs":
                kt_srcs_targets.add(f"//{pkg}:kt_srcs")
            elif fn == "ktlint_test" and pkg != "bazel/lint":
                stray_ktlint_tests.append(f"//{pkg}:{name}")

    return sorted(analysis_targets), kt_srcs_targets, build_pkgs, sorted(stray_ktlint_tests)


def _owning_package(rel_path: str, build_pkgs: set[str]) -> str | None:
    cur = rel_path.rsplit("/", 1)[0] if "/" in rel_path else ""
    while True:
        if cur in build_pkgs:
            return cur
        if not cur:
            return None
        cur = cur.rsplit("/", 1)[0] if "/" in cur else ""


def _find_uncovered_kt_packages(
    layout_manifest_path: Path,
    build_pkgs: set[str],
    kt_srcs_targets: set[str],
) -> list[str]:
    layout = json.loads(layout_manifest_path.read_text(encoding="utf-8"))
    files = layout.get("files", [])
    uncovered: set[str] = set()
    for rel in files:
        if not isinstance(rel, str) or rel.startswith("3rdparty/") or not rel.endswith(".kt"):
            continue
        pkg = _owning_package(rel, build_pkgs)
        if pkg is None:
            uncovered.add(rel)
        elif f"//{pkg}:kt_srcs" not in kt_srcs_targets:
            uncovered.add(f"//{pkg}")
    return sorted(uncovered)


def _load_checked_in_analysis_targets(bzl_path: Path) -> list[str]:
    tree = ast.parse(bzl_path.read_text(encoding="utf-8"), filename=str(bzl_path))
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
            and stmt.targets[0].id == "KOTLIN_ANALYSIS_TARGETS"
        ):
            val = ast.literal_eval(stmt.value)
            if not isinstance(val, list) or not all(isinstance(x, str) for x in val):
                raise ValueError("KOTLIN_ANALYSIS_TARGETS must be a list of strings")
            return val
    raise ValueError(f"KOTLIN_ANALYSIS_TARGETS not found in {bzl_path}")


def _find_uncovered_kt_files(
    layout_manifest_path: Path,
    kt_srcs_manifest_path: Path,
) -> list[str]:
    layout = json.loads(layout_manifest_path.read_text(encoding="utf-8"))
    files = layout.get("files", [])
    covered = set(json.loads(kt_srcs_manifest_path.read_text(encoding="utf-8")))
    uncovered = [
        rel
        for rel in files
        if isinstance(rel, str)
        and not rel.startswith("3rdparty/")
        and rel.endswith(".kt")
        and rel not in covered
    ]
    return sorted(uncovered)


def _eval_str_list_expr(node: ast.AST, env: dict[str, list[str]]) -> list[str] | None:
    if isinstance(node, ast.Name):
        return env.get(node.id)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left = _eval_str_list_expr(node.left, env)
        right = _eval_str_list_expr(node.right, env)
        if left is not None and right is not None:
            return [*left, *right]
        return None
    if isinstance(node, (ast.List, ast.Tuple)):
        out: list[str] = []
        for elt in node.elts:
            if isinstance(elt, ast.Constant) and isinstance(elt.value, str):
                out.append(elt.value)
            else:
                return None
        return out
    return None


def _load_sharded_ktlint_srcs(lint_build_path: Path) -> list[str]:
    tree = ast.parse(lint_build_path.read_text(encoding="utf-8"), filename=str(lint_build_path))
    env: dict[str, list[str]] = {}
    srcs: list[str] = []
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
        ):
            val = _eval_str_list_expr(stmt.value, env)
            if val is not None:
                env[stmt.targets[0].id] = val
            continue
        if not (isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call)):
            continue
        call = stmt.value
        if isinstance(call.func, ast.Name) and call.func.id == "ktlint_test":
            for kw in call.keywords:
                if kw.arg == "srcs":
                    val = _eval_str_list_expr(kw.value, env)
                    if val is not None:
                        srcs.extend(val)
    return srcs


def check_sync(
    starlark_manifest: Path,
    targets_bzl: Path,
    lint_build: Path,
    layout_manifest: Path | None = None,
    kt_srcs_manifest: Path | None = None,
) -> list[str]:
    expected_analysis, expected_kt_srcs, build_pkgs, stray_ktlint = _collect_expected_targets(
        starlark_manifest
    )
    actual_analysis = _load_checked_in_analysis_targets(targets_bzl)
    errors: list[str] = []

    if actual_analysis != sorted(set(actual_analysis)):
        errors.append("bazel/lint/kotlin_analysis_targets.bzl must be sorted and deduplicated")
    missing_analysis = sorted(set(expected_analysis) - set(actual_analysis))
    extra_analysis = sorted(set(actual_analysis) - set(expected_analysis))
    if missing_analysis:
        errors.append(
            "Missing from bazel/lint/kotlin_analysis_targets.bzl: " + ", ".join(missing_analysis)
        )
    if extra_analysis:
        errors.append(
            "Stale entries in bazel/lint/kotlin_analysis_targets.bzl: " + ", ".join(extra_analysis)
        )

    if stray_ktlint:
        errors.append(
            "Standalone ktlint_test outside bazel/lint/BUILD.bazel (export :kt_srcs instead): "
            + ", ".join(stray_ktlint)
        )

    if layout_manifest is not None:
        uncovered = _find_uncovered_kt_packages(layout_manifest, build_pkgs, expected_kt_srcs)
        if uncovered:
            errors.append(
                "Kotlin packages with .kt files missing :kt_srcs export: " + ", ".join(uncovered)
            )
        if kt_srcs_manifest is not None:
            uncovered_files = _find_uncovered_kt_files(layout_manifest, kt_srcs_manifest)
            if uncovered_files:
                errors.append(
                    "Kotlin .kt files missing from package :kt_srcs targets: "
                    + ", ".join(uncovered_files)
                )

    actual_kt_srcs_list = _load_sharded_ktlint_srcs(lint_build)
    if len(actual_kt_srcs_list) != len(set(actual_kt_srcs_list)):
        errors.append(
            "Duplicate :kt_srcs entries across ktlint_*_test shards in bazel/lint/BUILD.bazel"
        )
    missing_kt = sorted(expected_kt_srcs - set(actual_kt_srcs_list))
    extra_kt = sorted(set(actual_kt_srcs_list) - expected_kt_srcs)
    if missing_kt:
        errors.append(
            "Missing from ktlint_*_test shards in bazel/lint/BUILD.bazel: " + ", ".join(missing_kt)
        )
    if extra_kt:
        errors.append(
            "Stale entries in ktlint_*_test shards in bazel/lint/BUILD.bazel: "
            + ", ".join(extra_kt)
        )

    return errors


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--starlark-manifest", type=Path, required=True)
    parser.add_argument("--layout-manifest", type=Path, default=None)
    parser.add_argument("--kt-srcs-manifest", type=Path, default=None)
    parser.add_argument("--targets-bzl", type=Path, required=True)
    parser.add_argument("--lint-build", type=Path, required=True)
    args = parser.parse_args(argv)

    errors = check_sync(
        args.starlark_manifest,
        args.targets_bzl,
        args.lint_build,
        args.layout_manifest,
        args.kt_srcs_manifest,
    )
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
