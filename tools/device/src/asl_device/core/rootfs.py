"""Deterministic tarfile-based Linux guest rootfs builder."""

from __future__ import annotations

import io
import os
import posixpath
import stat
import tarfile
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

from .context import DeviceContext

UPSTREAM_ETC: dict[str, str] = {
    "passwd": "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/nonexistent:/bin/false\n",
    "group": "root:x:0:\nnogroup:x:65534:\n",
    "hosts": "127.0.0.1 localhost\n::1 localhost\n",
    "nsswitch.conf": "passwd: files\ngroup: files\nhosts: files dns\n",
}


def resolve_glibc_and_busybox(ctx: DeviceContext) -> tuple[str, str]:
    return ctx.resolve_data("guest_libc"), ctx.resolve_data("busybox")


class TarArchiveBuilder:
    """Writes deterministic GNU tar archives with fixed ownership and epoch mtime."""

    def __init__(self, tar: tarfile.TarFile, uid: int, gid: int) -> None:
        self._tar = tar
        self._uid = uid
        self._gid = gid
        self._created: set[str] = set()

    def _base_info(self, name: str) -> tarfile.TarInfo:
        info = tarfile.TarInfo(name=name)
        info.uid = self._uid
        info.gid = self._gid
        info.uname = ""
        info.gname = ""
        info.mtime = 0
        return info

    def directories(self, *names: str) -> None:
        for name in names:
            norm = name.strip("/")
            if not norm or norm in self._created:
                continue
            info = self._base_info(norm + "/")
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            self._tar.addfile(info)
            self._created.add(norm)

    def _ensure_parent_dirs(self, dst_path: str) -> None:
        missing: list[str] = []
        parent = posixpath.dirname(dst_path.strip("/"))
        while parent and parent not in (".", "/") and parent not in self._created:
            missing.append(parent)
            parent = posixpath.dirname(parent)
        for d in reversed(missing):
            self.directories(d)

    def add_bytes(self, name: str, data: bytes, mode: int = 0o644) -> None:
        info = self._base_info(name)
        info.type = tarfile.REGTYPE
        info.mode = mode
        info.size = len(data)
        self._tar.addfile(info, io.BytesIO(data))

    def add_file(self, name: str, src_path: str | Path, mode: int | None = 0o755) -> None:
        st = os.stat(src_path)
        info = self._base_info(name)
        info.type = tarfile.REGTYPE
        info.mode = stat.S_IMODE(st.st_mode) if mode is None else mode
        info.size = st.st_size
        with open(src_path, "rb") as fh:
            self._tar.addfile(info, fh)

    def add_symlink(self, name: str, target: str) -> None:
        info = self._base_info(name)
        info.type = tarfile.SYMTYPE
        info.linkname = target
        info.mode = 0o777
        self._tar.addfile(info)

    def add_etc(self) -> None:
        for name in sorted(UPSTREAM_ETC):
            self.add_bytes(f"etc/{name}", UPSTREAM_ETC[name].encode("utf-8"), 0o644)

    def add_glibc_and_busybox(
        self,
        ctx: DeviceContext,
        extra_dirs: Sequence[str] = (),
        applets: Sequence[str] = (),
    ) -> None:
        libc_path, busybox_path = resolve_glibc_and_busybox(ctx)
        base_dirs = (
            "bin",
            "etc",
            "lib",
            "lib/aarch64-linux-gnu",
            "lib64",
            "proc",
            "sys",
            "dev",
            "tmp",
            "mnt",
        )
        self.directories(*base_dirs, *extra_dirs)
        self.add_etc()
        lib_dir = Path(libc_path).parent
        for entry in sorted(lib_dir.iterdir(), key=lambda p: p.name):
            if entry.is_dir() or ".so" not in entry.name:
                continue
            self.add_file(f"lib/{entry.name}", entry, 0o755)
            self.add_symlink(f"lib/aarch64-linux-gnu/{entry.name}", f"../{entry.name}")
        self.add_file("bin/busybox", busybox_path, 0o755)
        for applet in applets:
            self.add_symlink(f"bin/{applet}", "busybox")

    def add_mapped_files(self, prefix: str, files: Mapping[str, str]) -> None:
        for rel in sorted(files):
            src = files[rel]
            st = os.stat(src)
            if not stat.S_ISREG(st.st_mode):
                continue
            dst = f"{prefix}/{rel.replace(os.sep, '/')}"
            self._ensure_parent_dirs(dst)
            self.add_file(dst, src, mode=None)

    def add_tree(self, root: str | Path) -> None:
        root_str = str(root)
        for dirpath, dirnames, filenames in os.walk(root_str):
            dirnames.sort()
            filenames.sort()
            rel_dir = os.path.relpath(dirpath, root_str)
            if rel_dir != ".":
                posix_dir = rel_dir.replace(os.sep, "/")
                st = os.lstat(dirpath)
                info = self._base_info(posix_dir + "/")
                info.type = tarfile.DIRTYPE
                info.mode = stat.S_IMODE(st.st_mode)
                self._tar.addfile(info)
                self._created.add(posix_dir)
            for fname in filenames:
                full = os.path.join(dirpath, fname)
                rel = fname if rel_dir == "." else os.path.join(rel_dir, fname)
                posix_rel = rel.replace(os.sep, "/")
                st = os.lstat(full)
                if stat.S_ISLNK(st.st_mode):
                    self.add_symlink(posix_rel, os.readlink(full))
                elif stat.S_ISREG(st.st_mode):
                    self.add_file(posix_rel, full, mode=None)

    def add_tar_reg_files(self, tar_path: str | Path, prefix: str) -> None:
        with tarfile.open(tar_path, "r:*") as src_tar:
            for member in src_tar:
                clean = posixpath.normpath(member.name).lstrip("/")
                if not clean or clean == "." or clean.startswith("..") or not member.isfile():
                    continue
                dst = f"{prefix}/{clean}"
                self._ensure_parent_dirs(dst)
                extracted = src_tar.extractfile(member)
                if extracted is None:
                    continue
                info = self._base_info(dst)
                info.type = tarfile.REGTYPE
                info.mode = 0o644
                info.size = member.size
                self._tar.addfile(info, extracted)


def write_tar_file(
    archive_path: str | Path,
    uid: int,
    gid: int,
    build: Callable[[TarArchiveBuilder], None],
) -> None:
    with tarfile.open(archive_path, "w", format=tarfile.GNU_FORMAT) as tf:
        build(TarArchiveBuilder(tf, uid, gid))


def build_tar_bytes(
    uid: int,
    gid: int,
    build: Callable[[TarArchiveBuilder], None],
) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tf:
        build(TarArchiveBuilder(tf, uid, gid))
    return buf.getvalue()
