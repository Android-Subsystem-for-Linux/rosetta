"""Generates TypeScript Protobuf bindings without shell word-splitting."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Run protoc with protoc-gen-ts.")
    parser.add_argument("--protoc", required=True)
    parser.add_argument("--plugin", required=True)
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--import-root", required=True)
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("--ts-opt", action="append", default=[])
    parser.add_argument("srcs", nargs="+")
    args = parser.parse_args(argv)

    os.makedirs(args.out_dir, exist_ok=True)
    cmd = [
        args.protoc,
        f"-I{args.import_root}",
        *(f"-I{inc}" for inc in args.include),
        f"--plugin=protoc-gen-ts={args.plugin}",
        *(f"--ts_opt={opt}" for opt in args.ts_opt),
        f"--ts_out={args.out_dir}",
        *args.srcs,
    ]
    res = subprocess.run(cmd, check=False)
    return res.returncode


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
