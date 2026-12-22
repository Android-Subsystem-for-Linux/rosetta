"""Packs a directory into a deterministic PAX tar archive (Python 3.9+ compatible)."""

from __future__ import annotations

import os
import stat
import sys
import tarfile


def make_tar_info(
    name: str,
    mode: int,
    size: int = 0,
    entry_type: bytes = tarfile.REGTYPE,
) -> tarfile.TarInfo:
    """Returns a deterministic TarInfo with zeroed ownership and timestamp."""
    ti = tarfile.TarInfo(name=name)
    ti.type = entry_type
    ti.size = size
    ti.mode = mode
    ti.mtime = 0
    ti.uid = 0
    ti.gid = 0
    ti.uname = ""
    ti.gname = ""
    return ti


def pack_tar(src_dir: str, out_tar: str, excludes: set[str]) -> None:
    """Creates a deterministic PAX tar with sorted paths, zeroed metadata, and normalized modes."""
    entries: list[tuple[str, str, bool]] = []
    for root, dirs, files in os.walk(src_dir):
        rel_root = os.path.relpath(root, src_dir).replace(os.sep, "/")
        if rel_root != ".":
            entries.append((rel_root, root, True))
        real_dirs: list[str] = []
        dir_symlinks: list[str] = []
        for name in sorted(dirs):
            if name in excludes:
                continue
            if os.path.islink(os.path.join(root, name)):
                dir_symlinks.append(name)
            else:
                real_dirs.append(name)
        dirs[:] = real_dirs
        for name in sorted([*files, *dir_symlinks]):
            full = os.path.join(root, name)
            rel = name if rel_root == "." else f"{rel_root}/{name}"
            entries.append((rel, full, False))

    with tarfile.open(out_tar, "w", format=tarfile.PAX_FORMAT) as tf:
        for rel, full, is_dir in entries:
            st = os.lstat(full)
            if stat.S_ISLNK(st.st_mode):
                ti = make_tar_info(rel, 0o777, entry_type=tarfile.SYMTYPE)
                ti.linkname = os.readlink(full)
                tf.addfile(ti)
            elif is_dir:
                tf.addfile(make_tar_info(rel, 0o755, entry_type=tarfile.DIRTYPE))
            else:
                mode = 0o755 if (st.st_mode & 0o111) else 0o644
                with open(full, "rb") as f:
                    tf.addfile(make_tar_info(rel, mode, size=st.st_size), f)


def main() -> None:
    if len(sys.argv) < 3:
        raise RuntimeError("usage: pack_tar.py <src_dir> <out_tar> [exclude_dir ...]")
    pack_tar(sys.argv[1], sys.argv[2], set(sys.argv[3:]))


if __name__ == "__main__":
    main()
