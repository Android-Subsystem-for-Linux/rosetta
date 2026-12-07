#!/usr/bin/env python3
"""Runs mypy --strict inside the hermetic cosmo-python runtime against CLI sources and .pyi stubs."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import tempfile


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cosmo-python", required=True)
    parser.add_argument("--config", required=True)
    parser.add_argument("--proto-dir", required=True)
    parser.add_argument("--src-dir", required=True)
    parser.add_argument("--test-dir", required=True)
    parser.add_argument("--runtime-roots", nargs="*", default=[])
    parser.add_argument("--dev-roots", nargs="*", default=[])
    args = parser.parse_args()

    cosmo = os.path.abspath(args.cosmo_python)
    config = os.path.abspath(args.config)
    proto_dir = os.path.abspath(args.proto_dir)
    src_dir = os.path.abspath(args.src_dir)
    test_dir = os.path.abspath(args.test_dir)
    runtime_dirs = [os.path.abspath(os.path.dirname(p)) for p in args.runtime_roots]
    dev_dirs = [os.path.abspath(os.path.dirname(p)) for p in args.dev_roots]

    sys_paths = dev_dirs + runtime_dirs + [proto_dir, src_dir, test_dir]

    with tempfile.TemporaryDirectory(prefix="devtools-mypy-") as tmp:
        tmp_home = os.path.join(tmp, "home")
        cache_dir = os.path.join(tmp, "cache")
        stubs_dir = os.path.join(tmp, "stubs")
        os.makedirs(tmp_home, exist_ok=True)
        os.makedirs(cache_dir, exist_ok=True)
        os.makedirs(stubs_dir, exist_ok=True)
        stubbed_pkgs: set[str] = set()
        for d in dev_dirs:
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
            if not any(pkg in os.listdir(d) for pkg in stubbed_pkgs)
        ]
        mypy_paths = [proto_dir, stubs_dir, *untyped_overridden, src_dir, test_dir]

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
            os.path.join(src_dir, "devtools_cli"),
            os.path.join(test_dir, "devtools_cli_tests"),
        ]
        cmd = [cosmo, *mypy_args] if os.name == "nt" else ["/bin/sh", cosmo, *mypy_args]
        env = dict(os.environ)
        env["TMPDIR"] = tmp_home
        env["TEMP"] = tmp_home
        env["TMP"] = tmp_home
        env["HOME"] = tmp_home
        env["MYPYPATH"] = os.pathsep.join(mypy_paths)
        res = subprocess.run(cmd, env=env)
        return res.returncode


if __name__ == "__main__":
    raise SystemExit(main())
