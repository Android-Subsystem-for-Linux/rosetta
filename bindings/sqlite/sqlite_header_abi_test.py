"""Validates the SQLite header/runtime version contract for `bindings/sqlite`.

Enforces exact three-way version parity:
`sqlite3.h` macro version == `SQLITE_VERSION` (`android_versions.bzl`) == `sqlite3_version`
exported by `libsqliteJni.so` (from `androidx.sqlite:sqlite-bundled`). Also verifies every
required `sqlite3_*` symbol in `_SQLITE_REQUIRED_EXPORTS` is declared in `sqlite3.h`.
"""

from __future__ import annotations

import os
import pathlib
import re
import subprocess
import sys

_SECTION_RE = re.compile(
    r"^\s*\[\s*(\d+)\]\s+\S+\s+\S+\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)"
)


def _resolve_runfile(raw: str) -> pathlib.Path:
    runfiles_dir = os.environ.get("RUNFILES_DIR") or os.environ.get("TEST_SRCDIR")
    if runfiles_dir:
        return pathlib.Path(runfiles_dir) / raw
    return pathlib.Path(raw)


def _expected_version_number(version: str) -> str:
    parts = version.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        raise ValueError(f"invalid SQLITE_VERSION {version!r}; expected X.Y.Z")
    major, minor, patch = (int(p) for p in parts)
    return str(major * 1_000_000 + minor * 1_000 + patch)


def _read_so_sqlite_version(readelf_path: pathlib.Path, so_path: pathlib.Path) -> str:
    dynsym_out = subprocess.check_output(
        [str(readelf_path), "--dyn-syms", "-W", str(so_path)],
        text=True,
    )
    sym_vaddr: int | None = None
    sym_size: int | None = None
    sym_shndx: int | None = None
    for line in dynsym_out.splitlines():
        parts = line.split()
        if len(parts) < 8:
            continue
        sym_name = parts[7].split("@", 1)[0]
        if sym_name == "sqlite3_version" and parts[6].isdigit():
            sym_vaddr = int(parts[1], 16)
            sym_size = int(parts[2], 0)
            sym_shndx = int(parts[6])
            break
    if sym_vaddr is None or sym_size is None or sym_shndx is None:
        raise ValueError(f"{so_path}: exported symbol 'sqlite3_version' not found")

    sec_out = subprocess.check_output(
        [str(readelf_path), "-S", "-W", str(so_path)],
        text=True,
    )
    sec_addr: int | None = None
    sec_off: int | None = None
    sec_size: int | None = None
    for line in sec_out.splitlines():
        match = _SECTION_RE.match(line)
        if match and int(match.group(1)) == sym_shndx:
            sec_addr = int(match.group(2), 16)
            sec_off = int(match.group(3), 16)
            sec_size = int(match.group(4), 16)
            break
    if sec_addr is None or sec_off is None or sec_size is None:
        raise ValueError(f"{so_path}: section [{sym_shndx}] for 'sqlite3_version' not found")

    rel = sym_vaddr - sec_addr
    if rel < 0 or sym_size <= 0 or rel + sym_size > sec_size:
        raise ValueError(
            f"{so_path}: sqlite3_version bounds (vaddr=0x{sym_vaddr:x}, size={sym_size}) "
            f"outside section [{sym_shndx}] (addr=0x{sec_addr:x}, size=0x{sec_size:x})"
        )
    file_off = sec_off + rel
    with so_path.open("rb") as fh:
        fh.seek(file_off)
        raw = fh.read(sym_size)
    if len(raw) != sym_size or b"\x00" not in raw:
        raise ValueError(f"{so_path}: invalid sqlite3_version payload {raw!r}")
    return raw.split(b"\x00", 1)[0].decode("ascii")


def main() -> int:
    if len(sys.argv) < 5:
        print(
            "usage: sqlite_header_abi_test.py <expected_version> <sqlite3.h> "
            "<libsqliteJni.so> <llvm-readelf> [required_exports...]",
            file=sys.stderr,
        )
        return 2

    expected_version = sys.argv[1]
    expected_version_number = _expected_version_number(expected_version)
    header_path = _resolve_runfile(sys.argv[2])
    so_path = _resolve_runfile(sys.argv[3])
    readelf_path = _resolve_runfile(sys.argv[4])
    required_symbols = [s for s in sys.argv[5:] if s.startswith("sqlite3_")]

    header = header_path.read_text(encoding="utf-8")
    ver_match = re.search(r'#define\s+SQLITE_VERSION\s+"([^"]+)"', header)
    num_match = re.search(r"#define\s+SQLITE_VERSION_NUMBER\s+(\d+)", header)
    if not ver_match or not num_match:
        print(f"missing SQLITE_VERSION macros in {header_path}", file=sys.stderr)
        return 1

    header_version = ver_match.group(1)
    header_version_number = num_match.group(1)
    if header_version != expected_version or header_version_number != expected_version_number:
        print(
            "sqlite3.h version mismatch: "
            f"header={header_version} ({header_version_number}) != "
            f"SQLITE_VERSION={expected_version} ({expected_version_number})",
            file=sys.stderr,
        )
        return 1

    so_version = _read_so_sqlite_version(readelf_path, so_path)
    if so_version != expected_version or so_version != header_version:
        print(
            "libsqliteJni.so version mismatch: "
            f"so={so_version!r}, header={header_version!r}, expected={expected_version!r}",
            file=sys.stderr,
        )
        return 1

    missing = [
        sym for sym in required_symbols if not re.search(rf"\b{re.escape(sym)}\s*\(", header)
    ]
    if missing:
        print(f"sqlite3.h missing required declarations: {missing}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
