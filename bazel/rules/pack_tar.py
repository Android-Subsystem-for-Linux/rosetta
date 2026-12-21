"""Packs a directory into a deterministic PAX tar archive (Python 3.9+ compatible)."""

from __future__ import annotations

import os
import stat
import sys
import tarfile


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
            ti = tarfile.TarInfo(name=rel)
            ti.mtime = 0
            ti.uid = 0
            ti.gid = 0
            ti.uname = ""
            ti.gname = ""
            if stat.S_ISLNK(st.st_mode):
                ti.type = tarfile.SYMTYPE
                ti.linkname = os.readlink(full)
                ti.mode = 0o777
                tf.addfile(ti)
            elif is_dir:
                ti.type = tarfile.DIRTYPE
                ti.mode = 0o755
                tf.addfile(ti)
            else:
                ti.type = tarfile.REGTYPE
                ti.size = st.st_size
                ti.mode = 0o755 if (st.st_mode & 0o111) else 0o644
                with open(full, "rb") as f:
                    tf.addfile(ti, f)


def main() -> None:
    if len(sys.argv) < 3:
        raise RuntimeError("usage: pack_tar.py <src_dir> <out_tar> [exclude_dir ...]")
    pack_tar(sys.argv[1], sys.argv[2], set(sys.argv[3:]))


if __name__ == "__main__":
    main()
