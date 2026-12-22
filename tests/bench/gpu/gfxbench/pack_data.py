#!/usr/bin/env python3
"""Pack benchmark data and config files into a deterministic tar archive."""

from __future__ import annotations

import sys
import tarfile
from pathlib import Path


def _relative_arcname(path: Path) -> str:
    parts = path.parts
    for idx in range(len(parts) - 1, -1, -1):
        if parts[idx] == "data":
            return "/".join(parts[idx + 1 :])
        if parts[idx] == "config":
            return "/".join(parts[idx:])
    for idx in range(len(parts) - 1, -1, -1):
        if parts[idx] == "shaders":
            return "gfx/" + "/".join(parts[idx:])
    raise ValueError(
        f"path does not contain a 'data', 'config', or 'shaders' directory segment: {path}"
    )


def _expand_args(raw_args: list[str]) -> list[str]:
    expanded: list[str] = []
    for arg in raw_args:
        if arg.startswith("@"):
            param_file = Path(arg[1:])
            for raw_line in param_file.read_text(encoding="utf-8").splitlines():
                line = raw_line.strip()
                if line:
                    expanded.append(line)
        else:
            expanded.append(arg)
    return expanded


def main(argv: list[str]) -> int:
    args = _expand_args(argv)
    if len(args) < 2:
        print("usage: pack_data.py OUTPUT.tar FILE [FILE ...]", file=sys.stderr)
        return 2
    out_path = Path(args[0])
    entries = sorted((_relative_arcname(Path(p)), Path(p)) for p in args[1:])
    with tarfile.open(out_path, "w", format=tarfile.GNU_FORMAT) as tf:
        for arcname, src in entries:
            info = tarfile.TarInfo(name=arcname)
            info.size = src.stat().st_size
            info.mode = 0o644
            info.mtime = 0
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            with src.open("rb") as fh:
                tf.addfile(info, fh)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
