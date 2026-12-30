#!/usr/bin/env python3
"""Runfiles-backed bootstrap for Cosmopolitan Python launchers and pytest suites."""

from __future__ import annotations

import contextlib
import importlib
import json
import os
import runpy
import sys
import tempfile
import zipfile
from typing import Any


def _load_manifest(manifest_path: str) -> dict[str, str]:
    mapping: dict[str, str] = {}
    with open(manifest_path, encoding="utf-8") as fh:
        for raw in fh:
            line = raw.rstrip("\r\n")
            if not line or " " not in line:
                continue
            key, target = line.split(" ", 1)
            mapping[key] = target
    return mapping


def _resolve_rf(
    rloc: str,
    runfiles_dir: str,
    manifest: dict[str, str] | None,
) -> str:
    if runfiles_dir:
        candidate = os.path.join(runfiles_dir, rloc)
        if os.path.exists(candidate):
            return os.path.abspath(candidate)
    if manifest is not None:
        direct = manifest.get(rloc)
        if direct:
            return os.path.abspath(direct)
        prefix = rloc.rstrip("/") + "/"
        for key, target in manifest.items():
            if key.startswith(prefix):
                rel_tail = key[len(prefix) :]
                depth = len(rel_tail.split("/"))
                base = target
                for _ in range(depth):
                    base = os.path.dirname(base)
                return os.path.abspath(base)
    if runfiles_dir:
        return os.path.abspath(os.path.join(runfiles_dir, rloc))
    raise RuntimeError(f"Unable to resolve Bazel runfile path: {rloc}")


def _add_unique(paths: list[str], path: str) -> None:
    if path and path not in paths:
        paths.append(path)


def _extract_wheel(whl_path: str, dst_root: str) -> None:
    with zipfile.ZipFile(whl_path, "r") as zf:
        for info in sorted(zf.infolist(), key=lambda i: i.filename):
            if info.is_dir():
                continue
            raw_name = info.filename.replace("\\", "/")
            if raw_name.startswith("/"):
                raise RuntimeError(f"{whl_path}: absolute path entry {info.filename!r}")
            parts = [p for p in raw_name.split("/") if p]
            if not parts or any(p in (".", "..") for p in parts):
                raise RuntimeError(f"{whl_path}: unsafe zip entry {info.filename!r}")
            if "__pycache__" in parts or parts[-1].endswith(".pyc"):
                continue
            dst_path = os.path.join(dst_root, *parts)
            os.makedirs(os.path.dirname(dst_path), exist_ok=True)
            with open(dst_path, "wb") as out:
                out.write(zf.read(info))


def main() -> int:
    if len(sys.argv) < 2:
        print("usage: cosmo_launcher_bootstrap.py <config.json> [args...]", file=sys.stderr)
        return 2

    os.environ.setdefault("PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION", "python")
    os.environ.setdefault("MULTIDICT_NO_EXTENSIONS", "1")

    config_path = os.path.abspath(sys.argv[1])
    app_args = sys.argv[2:]

    with open(config_path, encoding="utf-8") as fh:
        spec: dict[str, Any] = json.load(fh)

    runfiles_dir = os.environ.get("RUNFILES_DIR", "")
    manifest_file = os.environ.get("RUNFILES_MANIFEST_FILE", "")
    manifest = (
        _load_manifest(manifest_file) if manifest_file and os.path.isfile(manifest_file) else None
    )

    with contextlib.ExitStack() as stack:
        resolved_paths: list[str] = []
        for root in spec.get("import_roots", []):
            _add_unique(resolved_paths, _resolve_rf(str(root), runfiles_dir, manifest))
        for gen_dir in spec.get("generated_dirs", []):
            _add_unique(resolved_paths, _resolve_rf(str(gen_dir), runfiles_dir, manifest))

        wheels = spec.get("wheels", [])
        if wheels:
            tmp_base = os.environ.get("TEST_TMPDIR") or None
            wheel_site_dir = stack.enter_context(
                tempfile.TemporaryDirectory(prefix="cosmo-wheels-", dir=tmp_base)
            )
            for whl_rloc in wheels:
                _extract_wheel(_resolve_rf(str(whl_rloc), runfiles_dir, manifest), wheel_site_dir)
            _add_unique(resolved_paths, wheel_site_dir)

        sys.path[:0] = resolved_paths

        data_paths_raw: dict[str, str] = spec.get("data_paths", {})
        resolved_data = {
            key: _resolve_rf(rloc, runfiles_dir, manifest) for key, rloc in data_paths_raw.items()
        }
        runtime_env_payload = {
            "config": spec.get("config", {}),
            "data_paths": resolved_data,
            "runfiles_dir": runfiles_dir,
        }
        os.environ["PY_LAUNCHER_CONTEXT"] = json.dumps(runtime_env_payload)

        mode = str(spec.get("mode", "module"))
        if mode == "pytest":
            pytest_mod = importlib.import_module("pytest")
            test_files = [
                _resolve_rf(str(rf), runfiles_dir, manifest) for rf in spec.get("test_files", [])
            ]
            extra_args = [str(a) for a in spec.get("pytest_args", [])]
            pytest_argv = [
                "-p",
                "no:cacheprovider",
                "--import-mode=importlib",
                *extra_args,
                *test_files,
                *app_args,
            ]
            return int(pytest_mod.main(pytest_argv))

        entry_module = str(spec["entry_module"])
        sys.argv = [entry_module, *app_args]
        runpy.run_module(entry_module, run_name="__main__", alter_sys=True)
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
