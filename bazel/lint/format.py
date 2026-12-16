#!/usr/bin/env python3
"""Workspace formatter & rustfmt checker driven by Bazel toolchains."""

import argparse
import os
import subprocess
import sys


def collect_files(root: str, dirs: list[str], exts: tuple[str, ...], exclude_suffixes: tuple[str, ...] = ()) -> list[str]:
    result = []
    for sub in dirs:
        base = os.path.join(root, sub)
        if not os.path.isdir(base):
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = sorted(d for d in dirnames if d not in ("target", "build", "node_modules", ".git"))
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
    parser.add_argument("--rustfmt", required=True)
    parser.add_argument("--gofmt", default="")
    parser.add_argument("--clang-format", default="")
    parser.add_argument("--ktlint", default="")
    parser.add_argument("--edition-2024", nargs="*", default=[])
    parser.add_argument("--edition-2021", nargs="*", default=[])
    args = parser.parse_args()

    if args.check_rustfmt:
        rc = run_rustfmt(args.rustfmt, "2024", args.edition_2024, check=True)
        rc |= run_rustfmt(args.rustfmt, "2021", args.edition_2021, check=True)
        return 1 if rc != 0 else 0

    ws = os.environ.get("BUILD_WORKSPACE_DIRECTORY")
    if not ws:
        print("ERROR: BUILD_WORKSPACE_DIRECTORY is not set; run via `bazel run //bazel/lint:format`.", file=sys.stderr)
        return 2

    rust_2024 = collect_files(
        ws,
        ["bazel/overlays", "contracts", "framework", "guest", "runtime", "tests/bench/gfxbench", "tools"],
        (".rs",),
    )
    rust_2021 = collect_files(ws, ["tests/bench/a64bench/src"], (".rs",))
    go_files = collect_files(
        ws,
        ["runtime/core/sentry", "tests", "tools"],
        (".go",),
        exclude_suffixes=("_state_autogen.go", "abi_generated.go", ".pb.go"),
    )
    cpp_files = collect_files(
        ws,
        [
            "framework/bionic-compat",
            "runtime/display/native/bridge",
        ],
        (".c", ".cc", ".cpp", ".h", ".hpp"),
    )
    kt_files = collect_files(
        ws,
        ["app", "framework", "runtime", "devtools", "tools", "tests/android"],
        (".kt",),
    )

    rc = run_rustfmt(args.rustfmt, "2024", rust_2024, check=False)
    rc |= run_rustfmt(args.rustfmt, "2021", rust_2021, check=False)
    if args.gofmt and go_files:
        rc |= subprocess.run([args.gofmt, "-w"] + go_files, check=False).returncode
    if args.clang_format and cpp_files:
        rc |= subprocess.run([args.clang_format, "-i", "-style=file"] + cpp_files, cwd=ws, check=False).returncode
    if args.ktlint and kt_files:
        rc |= subprocess.run([args.ktlint, "--format"] + kt_files, cwd=ws, check=False).returncode
    return 1 if rc != 0 else 0


if __name__ == "__main__":
    raise SystemExit(main())
