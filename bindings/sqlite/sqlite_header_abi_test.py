"""Validates the SQLite header/runtime version contract for `bindings/sqlite`.

Enforces exact three-way version parity:
`sqlite3.h` macro version == `SQLITE_VERSION` (`android_versions.bzl`) == `sqlite3_version`
exported by `libsqliteJni.so` (from `androidx.sqlite:sqlite-bundled`). Also verifies every
required `sqlite3_*` symbol in `_SQLITE_REQUIRED_EXPORTS` is declared in `sqlite3.h`.
"""

from __future__ import annotations

import pathlib
import re
import sys

from elftools.elf.elffile import ELFFile
from elftools.elf.sections import SymbolTableSection
from python.runfiles import runfiles


def _resolve_runfile(raw: str) -> pathlib.Path:
    rf = runfiles.Create()
    if rf is not None:
        located = rf.Rlocation(raw)
        if located:
            return pathlib.Path(located)
    return pathlib.Path(raw)


def _expected_version_number(version: str) -> str:
    parts = version.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        raise ValueError(f"invalid SQLITE_VERSION {version!r}; expected X.Y.Z")
    major, minor, patch = (int(p) for p in parts)
    return str(major * 1_000_000 + minor * 1_000 + patch)


def _read_so_sqlite_version(so_path: pathlib.Path) -> str:
    with so_path.open("rb") as fh:
        elf = ELFFile(fh)
        dynsym = elf.get_section_by_name(".dynsym")
        if not isinstance(dynsym, SymbolTableSection):
            raise ValueError(f"{so_path}: missing .dynsym section")
        sym_vaddr: int | None = None
        sym_size: int | None = None
        sym_shndx: int | None = None
        for sym in dynsym.iter_symbols():
            if sym.name == "sqlite3_version" and isinstance(sym["st_shndx"], int):
                sym_vaddr = int(sym["st_value"])
                sym_size = int(sym["st_size"])
                sym_shndx = int(sym["st_shndx"])
                break
        if sym_vaddr is None or sym_size is None or sym_shndx is None:
            raise ValueError(f"{so_path}: exported symbol 'sqlite3_version' not found")

        sec = elf.get_section(sym_shndx)
        sec_addr = int(sec["sh_addr"])
        sec_off = int(sec["sh_offset"])
        sec_size = int(sec["sh_size"])
        rel = sym_vaddr - sec_addr
        if rel < 0 or sym_size <= 0 or rel + sym_size > sec_size:
            raise ValueError(
                f"{so_path}: sqlite3_version bounds (vaddr=0x{sym_vaddr:x}, size={sym_size}) "
                f"outside section [{sym_shndx}] (addr=0x{sec_addr:x}, size=0x{sec_size:x})"
            )
        fh.seek(sec_off + rel)
        raw = fh.read(sym_size)
    if len(raw) != sym_size or b"\x00" not in raw:
        raise ValueError(f"{so_path}: invalid sqlite3_version payload {raw!r}")
    return raw.split(b"\x00", 1)[0].decode("ascii")


def main() -> int:
    if len(sys.argv) < 4:
        print(
            "usage: sqlite_header_abi_test.py <expected_version> <sqlite3.h> "
            "<libsqliteJni.so> [required_exports...]",
            file=sys.stderr,
        )
        return 2

    expected_version = sys.argv[1]
    expected_version_number = _expected_version_number(expected_version)
    header_path = _resolve_runfile(sys.argv[2])
    so_path = _resolve_runfile(sys.argv[3])
    required_symbols = [s for s in sys.argv[4:] if s.startswith("sqlite3_")]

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

    so_version = _read_so_sqlite_version(so_path)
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
