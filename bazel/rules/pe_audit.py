"""Audits cross-built Windows PE DLLs using NDK llvm-readobj and raw PE header checks."""

from __future__ import annotations

import json
import re
import struct
import subprocess
import sys
from collections.abc import Mapping, Sequence
from typing import Any


def run_tool(args: Sequence[str]) -> str:
    res = subprocess.run(args, check=False, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"command failed ({res.returncode}): {' '.join(args)}\n{res.stderr}")
    return res.stdout


def parse_def_exports(def_path: str) -> tuple[set[str], set[str]]:
    """Returns `(all_exports, data_exports)` declared in a single-source `.def` file."""
    all_exports: set[str] = set()
    data_exports: set[str] = set()
    in_exports = False
    with open(def_path, encoding="utf-8") as f:
        for raw_line in f:
            line = raw_line.split(";", 1)[0].strip()
            if not line:
                continue
            upper = line.upper()
            if upper == "EXPORTS":
                in_exports = True
                continue
            if upper.startswith(("LIBRARY", "NAME", "SECTIONS", "VERSION")):
                in_exports = False
                continue
            if not in_exports:
                continue
            parts = line.split()
            name = parts[0].split("=", 1)[0]
            all_exports.add(name)
            if any(p.upper() == "DATA" for p in parts[1:]):
                data_exports.add(name)
    return all_exports, data_exports


def _rva_to_offset(pe: bytes, sections: Sequence[tuple[int, int, int, int]], rva: int) -> int:
    for vaddr, vsize, raw_size, raw_ptr in sections:
        span = max(vsize, raw_size)
        if vaddr <= rva < vaddr + span:
            return raw_ptr + (rva - vaddr)
    raise RuntimeError(f"RVA 0x{rva:x} not covered by any PE section")


def _audit_pe_binary(
    dll_path: str,
    *,
    expected_machine: str,
    require_chpe_v2: bool,
    expected_redirected: int,
) -> None:
    with open(dll_path, "rb") as f:
        pe = f.read()

    if len(pe) < 0x100 or pe[:2] != b"MZ":
        raise RuntimeError(f"{dll_path}: missing MZ DOS header")
    pe_off: int = struct.unpack_from("<I", pe, 0x3C)[0]
    if pe[pe_off : pe_off + 4] != b"PE\x00\x00":
        raise RuntimeError(f"{dll_path}: missing PE signature")

    coff_off = pe_off + 4
    machine, num_sections, _, _, _, opt_size, characteristics = struct.unpack_from(
        "<HHIIIHH", pe, coff_off
    )
    if (characteristics & 0x2000) == 0:
        raise RuntimeError(f"{dll_path}: IMAGE_FILE_DLL characteristic not set")

    opt_off = coff_off + 20
    magic: int = struct.unpack_from("<H", pe, opt_off)[0]
    if magic != 0x20B:
        raise RuntimeError(f"{dll_path}: expected PE32+ (0x20b), got 0x{magic:x}")

    entry_rva: int = struct.unpack_from("<I", pe, opt_off + 16)[0]
    if entry_rva != 0:
        raise RuntimeError(f"{dll_path}: AddressOfEntryPoint must be 0, got 0x{entry_rva:x}")

    image_base: int = struct.unpack_from("<Q", pe, opt_off + 24)[0]
    sec_off = opt_off + opt_size
    sections: list[tuple[int, int, int, int]] = []
    for i in range(num_sections):
        off = sec_off + i * 40
        vsize, vaddr, raw_size, raw_ptr = struct.unpack_from("<IIII", pe, off + 8)
        sections.append((vaddr, vsize, raw_size, raw_ptr))

    if expected_machine == "ARM64":
        if machine != 0xAA64:
            raise RuntimeError(
                f"{dll_path}: expected IMAGE_FILE_MACHINE_ARM64 (0xaa64), got 0x{machine:x}"
            )
    elif expected_machine == "ARM64EC":
        # ARM64EC PE images carry IMAGE_FILE_MACHINE_AMD64 (0x8664) or ARM64EC (0xa641)
        # depending on LLD output mode, paired with mandatory CHPE v2 LoadConfig metadata.
        if machine not in (0x8664, 0xA641):
            raise RuntimeError(
                f"{dll_path}: expected AMD64/ARM64EC PE machine (0x8664/0xa641), got 0x{machine:x}"
            )
    else:
        raise RuntimeError(f"unsupported expected_machine: {expected_machine!r}")

    if not require_chpe_v2:
        return

    # DataDirectory[10] = LoadConfigTable (offset 112 + 10 * 8 = 192 inside PE32+ OptionalHeader).
    load_cfg_rva, load_cfg_dir_size = struct.unpack_from("<II", pe, opt_off + 112 + 10 * 8)
    if load_cfg_rva == 0 or load_cfg_dir_size < 0x148:
        raise RuntimeError(
            f"{dll_path}: missing or undersized LoadConfigTable "
            f"(rva=0x{load_cfg_rva:x}, size=0x{load_cfg_dir_size:x}, want >= 0x148)"
        )
    lc_off = _rva_to_offset(pe, sections, load_cfg_rva)
    lc_size: int = struct.unpack_from("<I", pe, lc_off)[0]
    if lc_size < 0x148:
        raise RuntimeError(f"{dll_path}: LoadConfig.Size=0x{lc_size:x} < 0x148")

    # CHPEMetadataPointer sits at offset 0xC8 in IMAGE_LOAD_CONFIG_DIRECTORY64.
    chpe_va: int = struct.unpack_from("<Q", pe, lc_off + 0xC8)[0]
    if chpe_va <= image_base:
        raise RuntimeError(f"{dll_path}: invalid CHPEMetadataPointer=0x{chpe_va:x}")
    chpe_off = _rva_to_offset(pe, sections, chpe_va - image_base)
    chpe_version, _, _, _, redir_rva = struct.unpack_from("<IIIII", pe, chpe_off)
    redir_count: int = struct.unpack_from("<I", pe, chpe_off + 0x34)[0]
    if chpe_version != 2:
        raise RuntimeError(f"{dll_path}: CHPEMetadata.Version={chpe_version}, expected 2")
    if redir_rva == 0 or redir_count < expected_redirected:
        raise RuntimeError(
            f"{dll_path}: RedirectionMetadata incomplete "
            f"(rva=0x{redir_rva:x}, count={redir_count}, want >= {expected_redirected})"
        )


def audit_pe(readobj_bin: str, spec: Mapping[str, Any]) -> None:
    dll_path: str = spec["dll"]
    def_path: str = spec["def_file"]
    expected_machine: str = spec["expected_machine"]
    allowed_imports = {name.lower() for name in spec["allowed_imports"]}
    require_chpe_v2 = bool(spec.get("require_chpe_v2", False))
    raw_exports = set(spec.get("raw_exports", []))

    expected_exports, def_data_exports = parse_def_exports(def_path)
    if require_chpe_v2 and raw_exports != def_data_exports:
        raise RuntimeError(
            f"{dll_path}: raw_exports {sorted(raw_exports)} != .def DATA exports "
            f"{sorted(def_data_exports)}"
        )

    _audit_pe_binary(
        dll_path,
        expected_machine=expected_machine,
        require_chpe_v2=require_chpe_v2,
        expected_redirected=len(expected_exports - raw_exports),
    )

    exports_out = run_tool([readobj_bin, "--coff-exports", dll_path])
    imports_out = run_tool([readobj_bin, "--coff-imports", dll_path])
    actual_exports = set(re.findall(r"^\s*Name:\s*(\S+)\s*$", exports_out, flags=re.MULTILINE))
    actual_imports = {
        m.lower() for m in re.findall(r"^\s*Name:\s*(\S+)\s*$", imports_out, flags=re.MULTILINE)
    }

    if actual_exports != expected_exports:
        missing = sorted(expected_exports - actual_exports)
        extra = sorted(actual_exports - expected_exports)
        raise RuntimeError(
            f"{dll_path}: export mismatch vs {def_path} (missing={missing}, extra={extra})"
        )

    disallowed = sorted(actual_imports - allowed_imports)
    if disallowed:
        raise RuntimeError(
            f"{dll_path}: forbidden PE DLL imports {disallowed}; allowed={sorted(allowed_imports)}"
        )


def main() -> None:
    if len(sys.argv) != 4:
        raise RuntimeError("usage: pe_audit.py <llvm-readobj> <spec.json> <stamp.ok>")
    readobj_bin, spec_path, stamp_path = sys.argv[1:4]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)
    audit_pe(readobj_bin, spec)
    with open(stamp_path, "w", encoding="utf-8") as f:
        f.write("OK\n")


if __name__ == "__main__":
    main()
