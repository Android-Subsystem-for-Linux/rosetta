#!/usr/bin/env python3
"""Prepare extracted upstream gVisor source tree before overlaying thin Bazel shims.

Hashes the 11 unmodified upstream policy source files and records declaration metadata
into `_upstream_meta.bzl` so Bazel's evaluation of `test/syscalls/BUILD` emits the exact
frozen `policy.json` without modifying upstream BUILD or C++/Go sources.
"""

from __future__ import annotations

import ast
import hashlib
import json
import sys
from pathlib import Path

POLICY_SOURCES: tuple[str, ...] = (
    ".bazelrc",
    "images/default/bazelversion",
    "pkg/test/testutil/testutil.go",
    "test/runner/defs.bzl",
    "test/runner/gtest/gtest.go",
    "test/runner/main.go",
    "test/syscalls/BUILD",
    "test/syscalls/linux/BUILD",
    "tools/bazeldefs/defs.bzl",
    "tools/bazeldefs/platforms.bzl",
    "tools/defs.bzl",
)


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _kw_str(call: ast.Call, name: str) -> str | None:
    for kw in call.keywords:
        if (
            kw.arg == name
            and isinstance(kw.value, ast.Constant)
            and isinstance(kw.value.value, str)
        ):
            return kw.value.value
    return None


def _parse_syscalls_declarations(build_path: Path) -> dict[str, int]:
    tree = ast.parse(build_path.read_text(encoding="utf-8"), filename=str(build_path))
    lines: dict[str, int] = {}
    for stmt in tree.body:
        if not isinstance(stmt, ast.Expr) or not isinstance(stmt.value, ast.Call):
            continue
        call = stmt.value
        if not isinstance(call.func, ast.Name):
            continue
        if call.func.id in ("load", "package", "test_suite"):
            continue
        if call.func.id != "syscall_test":
            raise SystemExit(
                f"{build_path}:{stmt.lineno}: unsupported statement {call.func.id!r}"
            )
        test_label = _kw_str(call, "test")
        if not test_label or ":" not in test_label:
            raise SystemExit(
                f"{build_path}:{stmt.lineno}: syscall_test missing literal test label"
            )
        target = test_label.split(":", 1)[1]
        lines[target] = call.func.lineno
    return lines


def _parse_linux_binaries(build_path: Path) -> tuple[list[str], list[str]]:
    tree = ast.parse(build_path.read_text(encoding="utf-8"), filename=str(build_path))
    tests: list[str] = []
    aux: list[str] = []
    for stmt in tree.body:
        if not isinstance(stmt, ast.Expr) or not isinstance(stmt.value, ast.Call):
            continue
        call = stmt.value
        if not isinstance(call.func, ast.Name) or call.func.id != "cc_binary":
            continue
        name = _kw_str(call, "name")
        if not name:
            continue
        if name.endswith("_test"):
            tests.append(name)
        else:
            aux.append(name)
    tests.sort()
    aux.sort()
    return tests, aux


def main(argv: list[str]) -> int:
    if len(argv) != 5:
        raise SystemExit(
            f"usage: {argv[0]} <repo_dir> <release> <commit> <expected_bazel_version>"
        )
    repo_dir = Path(argv[1])
    release, commit, expected_bazel = argv[2], argv[3], argv[4]

    source_sha256: dict[str, str] = {}
    for rel in POLICY_SOURCES:
        path = repo_dir / rel
        if not path.is_file():
            raise SystemExit(f"missing upstream policy source: {path}")
        source_sha256[rel] = _sha256_file(path)

    actual_bazel = (repo_dir / "images/default/bazelversion").read_text(
        encoding="utf-8"
    ).strip()
    if actual_bazel != expected_bazel:
        raise SystemExit(
            f"upstream Bazel version is {actual_bazel!r}, expected {expected_bazel!r}"
        )

    decl_lines = _parse_syscalls_declarations(repo_dir / "test/syscalls/BUILD")
    binary_targets, aux_targets = _parse_linux_binaries(
        repo_dir / "test/syscalls/linux/BUILD"
    )

    meta_lines = [
        '"""Generated metadata from unmodified upstream gVisor release files."""',
        "",
        f"RELEASE = {json.dumps(release)}",
        f"COMMIT = {json.dumps(commit)}",
        f"BAZEL_VERSION = {json.dumps(expected_bazel)}",
        f"SOURCE_SHA256 = {json.dumps(source_sha256, indent = 4, sort_keys = True)}",
        f"DECLARATION_LINES = {json.dumps(decl_lines, indent = 4, sort_keys = True)}",
        f"DECLARED_TARGETS = {json.dumps(sorted(decl_lines.keys()), indent = 4)}",
        f"BINARY_TARGETS = {json.dumps(binary_targets, indent = 4)}",
        f"AUX_TARGETS = {json.dumps(aux_targets, indent = 4)}",
        "",
    ]
    (repo_dir / "_upstream_meta.bzl").write_text("\n".join(meta_lines), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
