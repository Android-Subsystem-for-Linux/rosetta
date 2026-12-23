"""Packs flat regular files into a deterministic POSIX ustar .tar.zst archive."""

from __future__ import annotations

import argparse
import os
import subprocess
import tarfile
import tempfile

from bazel.rules.pack_tar import make_tar_info


def _parse_entry(raw: str) -> tuple[str, str]:
    name, sep, src = raw.partition("=")
    if not sep or not name or not src:
        raise ValueError(f"expected NAME=PATH, got {raw!r}")
    if "/" in name or "\\" in name or name in (".", ".."):
        raise ValueError(f"tar entry must be a safe single-segment basename, got {name!r}")
    return name, src


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--zstd", required=True)
    parser.add_argument("--level", type=int, default=19)
    parser.add_argument("--long-log", type=int, default=25)
    parser.add_argument("--file", action="append", default=[], dest="files")
    args = parser.parse_args()

    entries = sorted((_parse_entry(item) for item in args.files), key=lambda pair: pair[0])
    if not entries:
        raise ValueError("at least one --file NAME=PATH is required")
    seen_names: set[str] = set()
    for name, _ in entries:
        if name in seen_names:
            raise ValueError(f"duplicate tar entry name: {name!r}")
        seen_names.add(name)

    with tempfile.TemporaryDirectory() as tmp:
        tar_path = os.path.join(tmp, "archive.tar")
        with tarfile.open(tar_path, "w", format=tarfile.USTAR_FORMAT) as tf:
            for name, src in entries:
                ti = make_tar_info(name, mode=0o644, size=os.path.getsize(src))
                with open(src, "rb") as fh:
                    tf.addfile(ti, fh)

        cmd = [args.zstd, f"-{args.level}", "-T1", "-q", "-f"]
        if args.long_log > 0:
            cmd.append(f"--long={args.long_log}")
        cmd.extend([tar_path, "-o", args.output])
        subprocess.run(cmd, check=True)


if __name__ == "__main__":
    main()
