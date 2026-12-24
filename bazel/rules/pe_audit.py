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


def _rva_to_offset(sections: Sequence[tuple[int, int, int, int]], rva: int, pe_len: int) -> int:
    for vaddr, _vsize, raw_size, raw_ptr in sections:
        if vaddr <= rva < vaddr + raw_size:
            off = raw_ptr + (rva - vaddr)
            if off < pe_len:
                return off
    raise RuntimeError(f"RVA 0x{rva:x} not backed by raw PE section data")


def _parse_export_rvas(exports_out: str) -> dict[str, int]:
    """Parses `{export_name: rva}` pairs from `llvm-readobj --coff-exports`."""
    exports: dict[str, int] = {}
    current_name: str | None = None
    for line in exports_out.splitlines():
        name_match = re.match(r"^\s*Name:\s*(\S+)\s*$", line)
        if name_match:
            current_name = name_match.group(1)
            continue
        rva_match = re.match(r"^\s*RVA:\s*0x([0-9a-fA-F]+)\s*$", line)
        if rva_match and current_name is not None:
            exports[current_name] = int(rva_match.group(1), 16)
            current_name = None
    return exports


def _audit_pe_binary(
    dll_path: str,
    *,
    expected_machine: str,
    require_chpe_v2: bool,
    expected_redirected: int,
    raw_export_rvas: Mapping[str, int],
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
    lc_off = _rva_to_offset(sections, load_cfg_rva, len(pe))
    lc_size: int = struct.unpack_from("<I", pe, lc_off)[0]
    if lc_size < 0x148:
        raise RuntimeError(f"{dll_path}: LoadConfig.Size=0x{lc_size:x} < 0x148")

    # CHPEMetadataPointer sits at offset 0xC8 in IMAGE_LOAD_CONFIG_DIRECTORY64.
    chpe_va: int = struct.unpack_from("<Q", pe, lc_off + 0xC8)[0]
    if chpe_va <= image_base:
        raise RuntimeError(f"{dll_path}: invalid CHPEMetadataPointer=0x{chpe_va:x}")
    chpe_off = _rva_to_offset(sections, chpe_va - image_base, len(pe))
    chpe_version, code_map_rva, code_map_count, _, redir_rva, disp_call, disp_ret = (
        struct.unpack_from("<IIIIIII", pe, chpe_off)
    )
    redir_count: int = struct.unpack_from("<I", pe, chpe_off + 0x34)[0]
    disp_fptr: int = struct.unpack_from("<I", pe, chpe_off + 0x48)[0]
    if chpe_version != 2:
        raise RuntimeError(f"{dll_path}: CHPEMetadata.Version={chpe_version}, expected 2")
    if code_map_rva == 0 or code_map_count == 0:
        raise RuntimeError(
            f"{dll_path}: CHPE CodeMap missing (rva=0x{code_map_rva:x}, count={code_map_count})"
        )
    if disp_call == 0 or disp_ret == 0 or disp_fptr == 0:
        raise RuntimeError(
            f"{dll_path}: CHPE dispatch pointers incomplete "
            f"(call=0x{disp_call:x}, ret=0x{disp_ret:x}, fptr=0x{disp_fptr:x})"
        )
    if redir_rva == 0 or redir_count < expected_redirected:
        raise RuntimeError(
            f"{dll_path}: RedirectionMetadata incomplete "
            f"(rva=0x{redir_rva:x}, count={redir_count}, want >= {expected_redirected})"
        )
    redir_off = _rva_to_offset(sections, redir_rva, len(pe))
    if redir_off + redir_count * 8 > len(pe):
        raise RuntimeError(f"{dll_path}: RedirectionMetadata overflows PE image")
    redirected_sources = {
        struct.unpack_from("<I", pe, redir_off + i * 8)[0] for i in range(redir_count)
    }
    bad_raw = [name for name, rva in sorted(raw_export_rvas.items()) if rva in redirected_sources]
    if bad_raw:
        raise RuntimeError(
            f"{dll_path}: raw DATA exports unexpectedly present in RedirectionMetadata: {bad_raw}"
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

    exports_out = run_tool([readobj_bin, "--coff-exports", dll_path])
    imports_out = run_tool([readobj_bin, "--coff-imports", dll_path])
    export_rvas = _parse_export_rvas(exports_out)
    actual_exports = set(export_rvas)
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

    _audit_pe_binary(
        dll_path,
        expected_machine=expected_machine,
        require_chpe_v2=require_chpe_v2,
        expected_redirected=len(expected_exports - raw_exports),
        raw_export_rvas={name: export_rvas[name] for name in raw_exports},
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
