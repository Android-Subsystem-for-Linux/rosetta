#!/usr/bin/env python3
"""Build a deterministic ARM64 Linux rootfs tar with Python 3.14, tritonclient[grpc], and models."""

from __future__ import annotations

import argparse
import io
import os
import posixpath
import stat
import tarfile
import zipfile
from pathlib import Path

_ETC_FILES: dict[str, str] = {
    "passwd": (
        "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/nonexistent:/bin/false\n"
    ),
    "group": "root:x:0:\nnogroup:x:65534:\n",
    "hosts": "127.0.0.1 localhost\n::1 localhost\n",
    "nsswitch.conf": "passwd: files\ngroup: files\nhosts: files dns\n",
}

_BUSYBOX_APPLETS = (
    "cat",
    "chmod",
    "cp",
    "ln",
    "ls",
    "mkdir",
    "rm",
    "sh",
    "sleep",
    "true",
)

_SKIP_PYTHON_PREFIXES = (
    "include/",
    "share/",
    "lib/tcl",
    "lib/tk",
    "lib/itcl",
    "lib/sqlite",
    "lib/tdbc",
    "lib/thread",
    "lib/pkgconfig/",
    "lib/python3.14/test/",
    "lib/python3.14/idlelib/",
    "lib/python3.14/tkinter/",
    "lib/python3.14/turtledemo/",
    "lib/python3.14/ensurepip/",
    "lib/python3.14/pydoc_data/",
    "lib/python3.14/lib2to3/",
)

_SKIP_WHEEL_PARTS = ("/tests/", "/testing/", "/doc/", "/docs/")


class _TarWriter:
    def __init__(self, tar: tarfile.TarFile) -> None:
        self._tar = tar
        self._dirs: set[str] = set()
        self._entries: set[str] = set()

    def _info(self, name: str) -> tarfile.TarInfo:
        info = tarfile.TarInfo(name=name)
        info.uid = 0
        info.gid = 0
        info.uname = ""
        info.gname = ""
        info.mtime = 0
        return info

    def ensure_dir(self, path: str, mode: int = 0o755) -> None:
        norm = path.strip("/")
        if not norm:
            return
        parts = norm.split("/")
        cur = ""
        for part in parts:
            cur = f"{cur}/{part}" if cur else part
            if cur in self._dirs:
                continue
            info = self._info(cur + "/")
            info.type = tarfile.DIRTYPE
            info.mode = mode if cur == norm else 0o755
            self._tar.addfile(info)
            self._dirs.add(cur)

    def add_bytes(self, dst: str, data: bytes, mode: int = 0o644) -> None:
        norm = dst.strip("/")
        if norm in self._entries:
            return
        self.ensure_dir(posixpath.dirname(norm))
        info = self._info(norm)
        info.type = tarfile.REGTYPE
        info.mode = mode
        info.size = len(data)
        self._tar.addfile(info, io.BytesIO(data))
        self._entries.add(norm)

    def add_file(self, dst: str, src: Path, mode: int | None = None) -> None:
        norm = dst.strip("/")
        if norm in self._entries:
            return
        self.ensure_dir(posixpath.dirname(norm))
        st = os.stat(src)
        info = self._info(norm)
        info.type = tarfile.REGTYPE
        info.mode = stat.S_IMODE(st.st_mode) if mode is None else mode
        info.size = st.st_size
        with src.open("rb") as fh:
            self._tar.addfile(info, fh)
        self._entries.add(norm)

    def add_symlink(self, dst: str, target: str) -> None:
        norm = dst.strip("/")
        if norm in self._entries:
            return
        self.ensure_dir(posixpath.dirname(norm))
        info = self._info(norm)
        info.type = tarfile.SYMTYPE
        info.linkname = target
        info.mode = 0o777
        self._tar.addfile(info)
        self._entries.add(norm)


def _should_keep_python_rel(rel: str) -> bool:
    if any(rel.startswith(prefix) for prefix in _SKIP_PYTHON_PREFIXES):
        return False
    if "__pycache__/" in rel or rel.endswith((".pyc", ".pyo", ".a", ".lib", ".dll")):
        return False
    return rel.startswith(("bin/", "lib/"))


def _add_python_tree(writer: _TarWriter, python_bin: str) -> None:
    anchor = Path(python_bin).parent.parent
    if not (anchor / "bin" / "python3.14").exists():
        raise RuntimeError(f"python root missing bin/python3.14 under {anchor}")

    entries: list[tuple[str, Path]] = []
    for dirpath, dirnames, filenames in os.walk(anchor):
        dirnames.sort()
        filenames.sort()
        rel_dir = os.path.relpath(dirpath, anchor)
        for fname in filenames:
            rel = fname if rel_dir == "." else f"{rel_dir}/{fname}"
            rel_posix = rel.replace(os.sep, "/")
            if _should_keep_python_rel(rel_posix):
                entries.append((rel_posix, Path(dirpath) / fname))

    for rel, src in sorted(entries, key=lambda item: item[0]):
        dst = f"opt/python/{rel}"
        if rel in ("bin/python", "bin/python3"):
            continue
        if src.is_file():
            mode = 0o755 if rel.startswith("bin/") or ".so" in src.name else 0o644
            writer.add_file(dst, src, mode=mode)

    writer.add_symlink("opt/python/bin/python3", "python3.14")
    writer.add_symlink("opt/python/bin/python", "python3.14")


def _add_wheels(writer: _TarWriter, wheel_paths: list[str]) -> None:
    for whl in sorted(wheel_paths):
        with zipfile.ZipFile(whl, "r") as zf:
            for member in sorted(zf.infolist(), key=lambda m: m.filename):
                if member.is_dir():
                    continue
                name = posixpath.normpath(member.filename).lstrip("/")
                if not name or name.startswith("..") or ".data/" in name:
                    continue
                padded = f"/{name}"
                if any(part in padded for part in _SKIP_WHEEL_PARTS):
                    continue
                if name.endswith((".pyi", ".a", ".h", ".hpp")):
                    continue
                data = zf.read(member.filename)
                mode = 0o755 if ".so" in posixpath.basename(name) else 0o644
                writer.add_bytes(f"opt/site-packages/{name}", data, mode=mode)


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--busybox", required=True)
    parser.add_argument("--glibc-lib", action="append", default=[])
    parser.add_argument("--extra-lib", action="append", default=[])
    parser.add_argument("--python-bin", required=True)
    parser.add_argument("--wheel", action="append", default=[])
    parser.add_argument("--model", action="append", default=[], help="NAME=PATH")
    parser.add_argument("--script", action="append", default=[], help="NAME=PATH")
    return parser.parse_args()


def main() -> None:
    args = _parse_args()
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    with tarfile.open(out_path, "w", format=tarfile.GNU_FORMAT) as tf:
        writer = _TarWriter(tf)
        for d in (
            "bin",
            "dev",
            "dev/shm",
            "etc",
            "lib",
            "lib/aarch64-linux-gnu",
            "lib64",
            "mnt",
            "opt",
            "opt/models",
            "opt/python",
            "opt/site-packages",
            "opt/test",
            "proc",
            "root",
            "sys",
            "tmp",
            "usr",
            "usr/bin",
            "usr/lib",
            "usr/lib/aarch64-linux-gnu",
        ):
            writer.ensure_dir(d, mode=0o1777 if d in ("tmp", "dev/shm") else 0o755)

        for name, content in sorted(_ETC_FILES.items()):
            writer.add_bytes(f"etc/{name}", content.encode("utf-8"), mode=0o644)

        for lib_raw in sorted(args.glibc_lib + args.extra_lib):
            p = Path(lib_raw)
            if ".so" not in p.name or not p.is_file():
                continue
            writer.add_file(f"lib/{p.name}", p, mode=0o755)
            writer.add_symlink(f"lib/aarch64-linux-gnu/{p.name}", f"../{p.name}")
            writer.add_symlink(f"usr/lib/aarch64-linux-gnu/{p.name}", f"../../../lib/{p.name}")

        writer.add_file("bin/busybox", Path(args.busybox), mode=0o755)
        for applet in _BUSYBOX_APPLETS:
            writer.add_symlink(f"bin/{applet}", "busybox")

        _add_python_tree(writer, args.python_bin)
        _add_wheels(writer, args.wheel)

        wrapper = (
            b"#!/bin/sh\n"
            b"export PYTHONHOME=/opt/python\n"
            b"export PYTHONPATH=/opt/site-packages${PYTHONPATH:+:$PYTHONPATH}\n"
            b"export LD_LIBRARY_PATH=/opt/python/lib:/lib/aarch64-linux-gnu:/lib"
            b"${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\n"
            b'exec /opt/python/bin/python3.14 "$@"\n'
        )
        writer.add_bytes("usr/bin/python3", wrapper, mode=0o755)
        writer.add_symlink("bin/python3", "../usr/bin/python3")

        for item in sorted(args.model):
            name, path = item.split("=", 1)
            writer.add_file(f"opt/models/{name}", Path(path), mode=0o644)

        for item in sorted(args.script):
            name, path = item.split("=", 1)
            writer.add_file(f"opt/test/{name}", Path(path), mode=0o755)


if __name__ == "__main__":
    main()
