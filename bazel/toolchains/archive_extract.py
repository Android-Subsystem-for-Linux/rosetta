"""Shared Python 3.9+ archive verification and ZIP extraction helpers for toolchain repo rules."""

from __future__ import annotations

import hashlib
import os
import shutil
import stat
import zipfile
from collections.abc import Callable

_CHUNK_SIZE = 1 << 20


def verify_sha1(path: str, expected: str) -> None:
    """Verifies a file's SHA-1 digest using chunked reads (Python 3.9+ compatible)."""
    h = hashlib.sha1()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(_CHUNK_SIZE)
            if not chunk:
                break
            h.update(chunk)
    actual = h.hexdigest().lower()
    if actual != expected.lower():
        raise RuntimeError(f"SHA-1 mismatch for {path}: expected {expected.lower()}, got {actual}")


def _materialize_symlink_fallback(dst: str, target: str) -> None:
    resolved = os.path.normpath(os.path.join(os.path.dirname(dst), target))
    if not os.path.exists(resolved):
        raise RuntimeError(f"Broken symlink fallback {dst} -> {target} ({resolved})")
    if os.path.isdir(resolved):
        shutil.copytree(resolved, dst)
    else:
        shutil.copy2(resolved, dst)


def _materialize_symlinks(deferred_symlinks: list[tuple[str, str]], archive_path: str) -> None:
    # Materialize symlinks after regular files exist (with copy fallback when symlinks fail).
    pending = deferred_symlinks
    for _ in range(4):
        next_pending: list[tuple[str, str]] = []
        for dst, target in pending:
            if os.path.lexists(dst):
                os.unlink(dst)
            try:
                os.symlink(target, dst)
            except OSError:
                resolved = os.path.normpath(os.path.join(os.path.dirname(dst), target))
                if os.path.exists(resolved):
                    _materialize_symlink_fallback(dst, target)
                else:
                    next_pending.append((dst, target))
        pending = next_pending
        if not pending:
            break
    if pending:
        raise RuntimeError(f"Unresolved symlinks while extracting {archive_path}: {pending[:5]}")


def extract_zip_entries(
    zip_path: str,
    out_dir: str,
    *,
    entry_mapper: Callable[[str], str | None] | None = None,
    strip_single_top_dir: bool = False,
) -> int:
    """Extracts selected ZIP entries into `out_dir`, preserving permissions and symlinks."""
    os.makedirs(out_dir, exist_ok=True)
    deferred_symlinks: list[tuple[str, str]] = []
    extracted = 0

    with zipfile.ZipFile(zip_path, "r") as zf:
        strip_prefix = ""
        if strip_single_top_dir:
            names = [n for n in zf.namelist() if n and not n.startswith("__MACOSX/")]
            top_dirs = {n.split("/", 1)[0] for n in names if "/" in n}
            if len(top_dirs) == 1:
                strip_prefix = next(iter(top_dirs)) + "/"

        for info in zf.infolist():
            name = info.filename
            if not name or name.startswith("__MACOSX/"):
                continue
            if entry_mapper is not None:
                rel = entry_mapper(name)
            elif strip_prefix and name.startswith(strip_prefix):
                rel = name[len(strip_prefix) :]
            else:
                rel = name
            if not rel or rel.endswith("/"):
                continue

            dst = os.path.join(out_dir, *rel.split("/"))
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            unix_mode = info.external_attr >> 16

            if stat.S_ISLNK(unix_mode):
                target = zf.read(info).decode("utf-8")
                deferred_symlinks.append((dst, target))
                continue

            with zf.open(info, "r") as src, open(dst, "wb") as out:
                shutil.copyfileobj(src, out, length=_CHUNK_SIZE)
            perm = stat.S_IMODE(unix_mode) & 0o777
            if perm:
                os.chmod(dst, perm)
            extracted += 1

    _materialize_symlinks(deferred_symlinks, zip_path)
    return extracted
