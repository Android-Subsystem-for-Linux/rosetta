#!/usr/bin/env python3
"""Extracts a Qodana JVM Community archive into a Bazel TreeArtifact directory."""

from __future__ import annotations

import pathlib
import subprocess
import sys
import zipfile


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        sys.stderr.write("usage: extract_qodana.py <archive> <out_dir>\n")
        return 2

    archive = pathlib.Path(argv[1])
    out_dir = pathlib.Path(argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)

    if sys.platform == "darwin" and archive.suffix == ".sit":
        subprocess.run(["ditto", "-xk", str(archive), str(out_dir)], check=True)
    elif archive.name.endswith(".tar.gz"):
        subprocess.run(["tar", "-xzf", str(archive), "-C", str(out_dir)], check=True)
    elif archive.suffix == ".zip":
        with zipfile.ZipFile(archive, "r") as zf:
            zf.extractall(out_dir)
    else:
        sys.stderr.write(f"Unsupported archive format: {archive.name} on {sys.platform}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
