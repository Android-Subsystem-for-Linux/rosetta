#!/usr/bin/env python3
"""Pack benchmark data files from a `data/` subtree into a deterministic tar archive."""

from __future__ import annotations

import sys
import tarfile
from pathlib import Path


def _relative_under_data(path: Path) -> str:
    parts = path.parts
    for idx in range(len(parts) - 1, -1, -1):
        if parts[idx] == "data":
            return "/".join(parts[idx + 1 :])
    raise ValueError(f"path does not contain a 'data' directory segment: {path}")


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print("usage: pack_data.py OUTPUT.tar FILE [FILE ...]", file=sys.stderr)
        return 2
    out_path = Path(argv[0])
    entries = sorted((_relative_under_data(Path(p)), Path(p)) for p in argv[1:])
    with tarfile.open(out_path, "w", format=tarfile.GNU_FORMAT) as tf:
        for arcname, src in entries:
            data = src.read_bytes()
            info = tarfile.TarInfo(name=arcname)
            info.size = len(data)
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
