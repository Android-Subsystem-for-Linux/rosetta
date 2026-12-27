"""Packs files from a directory into a deterministic ZIP/srcjar archive."""

import os
import sys
import zipfile


def pack_directory(src_dir: str, dest_zip: str, suffixes: tuple[str, ...] = ()) -> None:
    entries: list[tuple[str, str]] = []
    for root, _, files in os.walk(src_dir):
        for fn in files:
            if suffixes and not fn.endswith(suffixes):
                continue
            full = os.path.join(root, fn)
            rel = os.path.relpath(full, src_dir).replace(os.sep, "/")
            entries.append((rel, full))
    entries.sort()
    with zipfile.ZipFile(dest_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for rel, full in entries:
            zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
            zi.compress_type = zipfile.ZIP_DEFLATED
            with open(full, "rb") as f:
                zf.writestr(zi, f.read())


def main() -> None:
    src_dir, dest_zip = sys.argv[1:3]
    pack_directory(src_dir, dest_zip, tuple(sys.argv[3:]))


if __name__ == "__main__":
    main()
