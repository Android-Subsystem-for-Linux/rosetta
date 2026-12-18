#!/usr/bin/env python3
"""Verifies SHA-1 digests and extracts Android SDK platform and Linux build-tools archives for RBE."""

import hashlib
import os
import stat
import sys
import zipfile


def verify_sha1(path: str, expected: str) -> None:
    h = hashlib.sha1()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    actual = h.hexdigest().lower()
    if actual != expected.lower():
        sys.exit(f"SHA-1 mismatch for {path}: expected {expected}, got {actual}")


def extract_zip(archive_path: str, dest_dir: str) -> None:
    os.makedirs(dest_dir, exist_ok=True)
    with zipfile.ZipFile(archive_path, "r") as zf:
        names = [n for n in zf.namelist() if n and not n.startswith("__MACOSX/")]
        top_dirs = {n.split("/", 1)[0] for n in names if "/" in n}
        strip_prefix = (next(iter(top_dirs)) + "/") if len(top_dirs) == 1 else ""

        for info in zf.infolist():
            name = info.filename
            if not name or name.startswith("__MACOSX/"):
                continue
            rel = (
                name[len(strip_prefix) :]
                if (strip_prefix and name.startswith(strip_prefix))
                else name
            )
            if not rel or rel.endswith("/"):
                continue
            target = os.path.join(dest_dir, rel)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            mode = (info.external_attr >> 16) & 0o7777
            if stat.S_ISLNK(info.external_attr >> 16):
                link_target = zf.read(info).decode("utf-8")
                if os.path.lexists(target):
                    os.unlink(target)
                os.symlink(link_target, target)
            else:
                with zf.open(info, "r") as src, open(target, "wb") as dst:
                    while True:
                        buf = src.read(1 << 20)
                        if not buf:
                            break
                        dst.write(buf)
                if mode:
                    os.chmod(target, mode & 0o777)


def main() -> int:
    if len(sys.argv) != 7:
        sys.exit(
            "Usage: extract_linux_sdk.py <platform.zip> <platform_sha1> <platform_dest> "
            "<build_tools.zip> <build_tools_sha1> <build_tools_dest>"
        )
    plat_zip, plat_sha1, plat_dest, bt_zip, bt_sha1, bt_dest = sys.argv[1:7]
    verify_sha1(plat_zip, plat_sha1)
    verify_sha1(bt_zip, bt_sha1)
    extract_zip(plat_zip, plat_dest)
    extract_zip(bt_zip, bt_dest)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
