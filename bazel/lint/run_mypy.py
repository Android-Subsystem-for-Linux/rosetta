#!/usr/bin/env python3
"""Runs mypy --strict inside the hermetic host CPython runtime from a Bazel config JSON."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from typing import Any

from python.runfiles import runfiles


def _resolve_rf(rloc: str, runfiles_dir: str, rf: runfiles._Runfiles | None) -> str:
    if runfiles_dir:
        candidate = os.path.join(runfiles_dir, rloc)
        if os.path.exists(candidate):
            return os.path.abspath(candidate)
    if rf is not None:
        resolved = rf.Rlocation(rloc)
        if resolved:
            return os.path.abspath(resolved)
    if runfiles_dir:
        return os.path.abspath(os.path.join(runfiles_dir, rloc))
    raise RuntimeError(f"Unable to resolve Bazel runfile path: {rloc}")


def _dedupe(items: list[str]) -> list[str]:
    seen: set[str] = set()
    out: list[str] = []
    for item in items:
        if item and item not in seen:
            seen.add(item)
            out.append(item)
    return out


_MYPY_OWN_PKGS = frozenset(
    {
        "ast_serialize",
        "librt",
        "mypy",
        "mypy_extensions",
        "pathspec",
        "typing_extensions",
    }
)


def _is_mypy_own_dir(path: str) -> bool:
    if not os.path.isdir(path):
        return False
    for entry in os.listdir(path):
        stem = entry[:-3] if entry.endswith(".py") else entry
        if stem in _MYPY_OWN_PKGS:
            return True
    return False


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: run_mypy.py <mypy_config.json>", file=sys.stderr)
        return 2

    rf = runfiles.Create()
    rf_env_dir = rf.EnvVars().get("RUNFILES_DIR", "") if rf is not None else ""
    runfiles_dir = os.environ.get("RUNFILES_DIR") or os.environ.get("TEST_SRCDIR") or rf_env_dir
    if not runfiles_dir and rf is None:
        print("ERROR: RUNFILES_DIR or TEST_SRCDIR must be set", file=sys.stderr)
        return 2

    config_json_path = (
        sys.argv[1] if os.path.isfile(sys.argv[1]) else _resolve_rf(sys.argv[1], runfiles_dir, rf)
    )
    with open(config_json_path, encoding="utf-8") as fh:
        spec: dict[str, Any] = json.load(fh)

    config = _resolve_rf(str(spec["config"]), runfiles_dir, rf)
    python_version = str(spec.get("python_version", ""))
    import_roots = _dedupe(
        [_resolve_rf(str(p), runfiles_dir, rf) for p in spec.get("import_roots", [])]
    )
    generated_dirs = _dedupe(
        [_resolve_rf(str(p), runfiles_dir, rf) for p in spec.get("generated_dirs", [])]
    )
    runtime_dirs = _dedupe(
        [_resolve_rf(str(p), runfiles_dir, rf) for p in spec.get("runtime_dep_roots", [])]
    )
    dev_dirs = _dedupe(
        [_resolve_rf(str(p), runfiles_dir, rf) for p in spec.get("dev_dep_roots", [])]
    )
    targets = _dedupe([_resolve_rf(str(p), runfiles_dir, rf) for p in spec.get("targets", [])])
    if not targets:
        print("ERROR: mypy_test has no target Python files", file=sys.stderr)
        return 2

    sys_paths = _dedupe(dev_dirs + runtime_dirs + generated_dirs + import_roots)
    tmp_base = os.environ.get("TEST_TMPDIR") or None

    with tempfile.TemporaryDirectory(prefix="mypy-", dir=tmp_base) as tmp:
        tmp_home = os.path.join(tmp, "home")
        cache_dir = os.path.join(tmp, "cache")
        stubs_dir = os.path.join(tmp, "stubs")
        os.makedirs(tmp_home, exist_ok=True)
        os.makedirs(cache_dir, exist_ok=True)
        os.makedirs(stubs_dir, exist_ok=True)

        stubbed_pkgs: set[str] = set()
        for d in dev_dirs:
            if not os.path.isdir(d):
                continue
            for entry in os.listdir(d):
                if entry.endswith("-stubs"):
                    pkg_name = entry[: -len("-stubs")]
                    stubbed_pkgs.add(pkg_name)
                    dst = os.path.join(stubs_dir, pkg_name)
                    if not os.path.exists(dst):
                        os.symlink(os.path.join(d, entry), dst)

        untyped_overridden = [
            d
            for d in runtime_dirs
            if os.path.isdir(d)
            and not _is_mypy_own_dir(d)
            and not any(pkg in os.listdir(d) for pkg in stubbed_pkgs)
        ]
        # Exclude stub-only directories (already symlinked into stubs_dir) and mypy's own
        # internal packages (which would shadow mypy's bundled typeshed stubs) from MYPYPATH,
        # while keeping typed dev packages such as pytest visible to test files.
        typed_dev_dirs = [
            d
            for d in dev_dirs
            if os.path.isdir(d)
            and not _is_mypy_own_dir(d)
            and not any(entry.endswith("-stubs") for entry in os.listdir(d))
        ]
        mypy_paths = _dedupe(
            [*generated_dirs, stubs_dir, *untyped_overridden, *typed_dev_dirs, *import_roots]
        )

        runner = (
            "import runpy, sys; "
            f"sys.path[:0] = {sys_paths!r}; "
            "sys.argv = ['mypy', *sys.argv[1:]]; "
            "runpy.run_module('mypy', run_name='__main__')"
        )
        mypy_args = [
            "-I",
            "-c",
            runner,
            "--config-file",
            config,
            "--cache-dir",
            cache_dir,
            "--no-incremental",
            "--strict",
            "--explicit-package-bases",
            "--namespace-packages",
        ]
        if python_version:
            mypy_args.extend(["--python-version", python_version])
        mypy_args.extend(targets)
        cmd = [os.path.abspath(sys.executable), *mypy_args]
        env = dict(os.environ)
        env["TMPDIR"] = tmp_home
        env["TEMP"] = tmp_home
        env["TMP"] = tmp_home
        env["HOME"] = tmp_home
        env["MYPYPATH"] = os.pathsep.join(mypy_paths)
        main_dir = os.path.join(runfiles_dir, "_main") if runfiles_dir else os.getcwd()
        cwd = main_dir if os.path.isdir(main_dir) else (runfiles_dir or os.getcwd())
        res = subprocess.run(cmd, env=env, cwd=cwd, check=False)
        return res.returncode


if __name__ == "__main__":
    raise SystemExit(main())
