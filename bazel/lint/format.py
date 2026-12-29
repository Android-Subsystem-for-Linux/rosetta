#!/usr/bin/env python3
"""Workspace formatter & format/lint checker driven by Bazel toolchains."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from collections.abc import Callable


def _load_walk_config(root: str) -> tuple[dict[str, list[str]], set[str], set[str]]:
    cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "starlark_walk.json")
    with open(cfg_path, encoding="utf-8") as f:
        data: dict[str, list[str]] = json.load(f)
    skip_dirs = set(data["skip_dirs"])
    skip_rel_dirs = set(data.get("skip_rel_dirs", []))
    ignore_path = os.path.join(root, ".bazelignore")
    if os.path.isfile(ignore_path):
        with open(ignore_path, encoding="utf-8") as f:
            for raw in f:
                entry = raw.strip().rstrip("/")
                if not entry or entry.startswith(("#", ".")):
                    continue
                skip_rel_dirs.add(entry)
    return data, skip_dirs, skip_rel_dirs


def _walk_workspace(
    root: str,
    skip_dirs: set[str],
    skip_rel_dirs: set[str],
    match_name: Callable[[str], bool],
    *,
    relative: bool,
) -> list[str]:
    result: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root):
        rel_dir = os.path.relpath(dirpath, root)
        rel_dir = "" if rel_dir == "." else rel_dir.replace(os.sep, "/")
        kept: list[str] = []
        for d in sorted(dirnames):
            if d.startswith((".", "bazel-")) or d in skip_dirs:
                continue
            child_rel = f"{rel_dir}/{d}" if rel_dir else d
            if child_rel in skip_rel_dirs:
                continue
            kept.append(d)
        dirnames[:] = kept
        for name in sorted(filenames):
            if match_name(name):
                if relative:
                    result.append(f"{rel_dir}/{name}" if rel_dir else name)
                else:
                    result.append(os.path.join(dirpath, name))
    return result


def collect_starlark_files(root: str) -> list[str]:
    cfg, skip_dirs, skip_rel_dirs = _load_walk_config(root)
    exact_names = set(cfg["starlark_exact_names"])
    suffixes = tuple(cfg["starlark_suffixes"])
    return _walk_workspace(
        root,
        skip_dirs,
        skip_rel_dirs,
        lambda name: name in exact_names or name.endswith(suffixes),
        relative=True,
    )


def collect_python_files(root: str) -> list[str]:
    _cfg, skip_dirs, skip_rel_dirs = _load_walk_config(root)
    return _walk_workspace(
        root,
        skip_dirs,
        skip_rel_dirs,
        lambda name: name.endswith(".py"),
        relative=False,
    )


def check_buildifier(buildifier_bin: str, manifest_path: str, repo_dir: str, warnings: str) -> int:
    with open(manifest_path, encoding="utf-8") as f:
        manifest: dict[str, str] = json.load(f)
    if not manifest:
        return 0
    tmp_base = os.environ.get("TEST_TMPDIR") or None
    with tempfile.TemporaryDirectory(prefix="buildifier-ws-", dir=tmp_base) as tmp_dir:
        rel_paths: list[str] = []
        for staged_rel, ws_rel in sorted(manifest.items(), key=lambda kv: kv[1]):
            src = os.path.realpath(os.path.join(repo_dir, staged_rel))
            dst = os.path.join(tmp_dir, ws_rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            os.symlink(src, dst)
            rel_paths.append(ws_rel)
        cmd = [buildifier_bin, "-mode=check", "-lint=warn"]
        if warnings:
            cmd.append(f"-warnings={warnings}")
        cmd.extend(rel_paths)
        res = subprocess.run(cmd, cwd=tmp_dir, check=False)
        return 1 if res.returncode != 0 else 0


def _load_runfiles_list(list_path: str) -> list[str]:
    runfiles_dir = os.environ.get("RUNFILES_DIR") or os.environ.get("TEST_SRCDIR") or ""
    paths: list[str] = []
    with open(list_path, encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line:
                continue
            paths.append(os.path.join(runfiles_dir, line) if runfiles_dir else line)
    return paths


def check_ruff(ruff_bin: str, config_path: str, files: list[str], *, format_only: bool) -> int:
    if not files:
        return 0
    if format_only:
        cmd = [ruff_bin, "format", "--check", "--diff", "--no-cache", "--config", config_path]
    else:
        cmd = [ruff_bin, "check", "--no-cache", "--config", config_path]
    cmd.extend(files)
    res = subprocess.run(cmd, check=False)
    return 1 if res.returncode != 0 else 0


def collect_files(
    root: str,
    dirs: list[str],
    exts: tuple[str, ...],
    exclude_suffixes: tuple[str, ...] = (),
    skip_rel_dirs: set[str] | None = None,
) -> list[str]:
    result: list[str] = []
    rel_skips = skip_rel_dirs or set()
    for sub in dirs:
        base = os.path.join(root, sub)
        if not os.path.isdir(base):
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            rel_dir = os.path.relpath(dirpath, root).replace(os.sep, "/")
            kept: list[str] = []
            for d in sorted(dirnames):
                if d in ("target", "node_modules", ".git"):
                    continue
                child_rel = f"{rel_dir}/{d}" if rel_dir != "." else d
                if child_rel in rel_skips:
                    continue
                kept.append(d)
            dirnames[:] = kept
            for name in sorted(filenames):
                if not name.endswith(exts):
                    continue
                if any(name.endswith(sfx) for sfx in exclude_suffixes):
                    continue
                result.append(os.path.join(dirpath, name))
    return result


def run_rustfmt(rustfmt_bin: str, edition: str, files: list[str], check: bool) -> int:
    if not files:
        return 0
    cmd = [rustfmt_bin, "--edition", edition]
    if check:
        cmd.append("--check")
    cmd.extend(files)
    res = subprocess.run(cmd, check=False)
    return res.returncode


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check-rustfmt", action="store_true")
    parser.add_argument("--check-clang-format", action="store_true")
    parser.add_argument("--check-buildifier", action="store_true")
    parser.add_argument("--check-ruff", action="store_true")
    parser.add_argument("--check-ruff-format", action="store_true")
    parser.add_argument("--rustfmt", default="")
    parser.add_argument("--gofmt", default="")
    parser.add_argument("--clang-format", default="")
    parser.add_argument("--ktlint", default="")
    parser.add_argument("--buildifier", default="")
    parser.add_argument("--buildifier-warnings", default="")
    parser.add_argument("--ruff", default="")
    parser.add_argument("--ruff-config", default="")
    parser.add_argument("--files-list", default="")
    parser.add_argument("--manifest", default="")
    parser.add_argument("--repo-dir", default="")
    parser.add_argument("--edition-2024", nargs="*", default=[])
    parser.add_argument("files", nargs="*")
    args = parser.parse_args()

    if args.check_rustfmt:
        if not args.rustfmt:
            print("ERROR: --rustfmt is required with --check-rustfmt", file=sys.stderr)
            return 2
        rc = run_rustfmt(args.rustfmt, "2024", args.edition_2024, check=True)
        return 1 if rc != 0 else 0

    if args.check_clang_format:
        if not args.clang_format:
            print("ERROR: --clang-format is required with --check-clang-format", file=sys.stderr)
            return 2
        if not args.files:
            return 0
        res = subprocess.run(
            [args.clang_format, "--dry-run", "-Werror", "-style=file", *args.files],
            check=False,
        )
        return 1 if res.returncode != 0 else 0

    if args.check_buildifier:
        if not args.buildifier or not args.manifest or not args.repo_dir:
            print(
                "ERROR: --buildifier, --manifest, and --repo-dir are required with --check-buildifier",
                file=sys.stderr,
            )
            return 2
        return check_buildifier(
            args.buildifier, args.manifest, args.repo_dir, args.buildifier_warnings
        )

    if args.check_ruff or args.check_ruff_format:
        if not args.ruff or not args.ruff_config:
            print(
                "ERROR: --ruff and --ruff-config are required with --check-ruff / --check-ruff-format",
                file=sys.stderr,
            )
            return 2
        target_files = _load_runfiles_list(args.files_list) if args.files_list else list(args.files)
        return check_ruff(
            args.ruff,
            args.ruff_config,
            target_files,
            format_only=bool(args.check_ruff_format),
        )

    ws = os.environ.get("BUILD_WORKSPACE_DIRECTORY")
    if not ws:
        print(
            "ERROR: BUILD_WORKSPACE_DIRECTORY is not set; run via `bazel run //bazel/lint:format`.",
            file=sys.stderr,
        )
        return 2

    _cfg, _skip_dirs, skip_rel_dirs = _load_walk_config(ws)
    rust_2024 = collect_files(
        ws,
        [
            "bazel/toolchains/smoke",
            "bindings",
            "contracts",
            "framework",
            "guest",
            "runtime",
            "tests/graphics",
            "tools",
        ],
        (".rs",),
        skip_rel_dirs=skip_rel_dirs,
    )
    go_files = collect_files(
        ws,
        ["app", "bazel/toolchains/smoke", "contracts", "framework", "runtime", "tests", "tools"],
        (".go",),
        exclude_suffixes=("_state_autogen.go", "abi_generated.go", "dbus_generated.go", ".pb.go"),
        skip_rel_dirs=skip_rel_dirs,
    )
    cpp_files = collect_files(
        ws,
        [
            "bazel/toolchains/smoke",
            "bindings/bhook",
            "bindings/bluez",
            "bindings/oboe",
            "bindings/pulseaudio",
            "framework/gobind/go",
            "guest/codec/vaapi",
            "guest/graphics",
            "guest/xta64/linux/interop",
            "guest/xta64/wine/core/interop",
            "guest/xta64/wine/tests",
            "runtime/graphics/rust/server/bridge",
            "runtime/executor",
            "runtime/sentry",
            "tests/bench",
            "tests/graphics",
            "tests/ntsync",
            "tests/wine",
        ],
        (".c", ".cc", ".cpp", ".h", ".hpp"),
        skip_rel_dirs=skip_rel_dirs,
    )
    kt_files = collect_files(
        ws,
        ["app", "contracts", "devtools", "framework", "runtime", "tests", "tools"],
        (".kt",),
        skip_rel_dirs=skip_rel_dirs,
    )
    py_files = collect_python_files(ws)

    rc = run_rustfmt(args.rustfmt, "2024", rust_2024, check=False) if args.rustfmt else 0
    if args.gofmt and go_files:
        rc |= subprocess.run([args.gofmt, "-w", *go_files], check=False).returncode
    if args.clang_format and cpp_files:
        rc |= subprocess.run(
            [args.clang_format, "-i", "-style=file", *cpp_files], cwd=ws, check=False
        ).returncode
    if args.ktlint and kt_files:
        rc |= subprocess.run([args.ktlint, "--format", *kt_files], cwd=ws, check=False).returncode
    starlark_files = collect_starlark_files(ws)
    if args.buildifier and starlark_files:
        rc |= subprocess.run(
            [args.buildifier, "-mode=fix", *starlark_files], cwd=ws, check=False
        ).returncode
    if args.ruff and py_files:
        ruff_cfg = os.path.join(ws, "pyproject.toml")
        rc |= subprocess.run(
            [
                args.ruff,
                "check",
                "--select",
                "I",
                "--fix",
                "--no-cache",
                "--config",
                ruff_cfg,
                *py_files,
            ],
            cwd=ws,
            check=False,
        ).returncode
        rc |= subprocess.run(
            [args.ruff, "format", "--no-cache", "--config", ruff_cfg, *py_files],
            cwd=ws,
            check=False,
        ).returncode
    return 1 if rc != 0 else 0


if __name__ == "__main__":
    raise SystemExit(main())
