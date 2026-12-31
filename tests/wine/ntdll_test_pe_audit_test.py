"""Build-time PE structural and import/resource audit for Wine 11.16 ntdll_test executables."""

from __future__ import annotations

import argparse
import json
import re
import struct
import subprocess
import sys
from pathlib import Path

_ALLOWED_IMPORTS = frozenset({"kernel32.dll", "user32.dll", "ntdll.dll", "msvcrt.dll"})
_EXPECTED_MODULES = ("exception", "thread", "wow64", "virtual")
_EXPECTED_TESTDLL_EXPORTS = frozenset({"seen_thread_attach", "seen_thread_detach"})


def _run_readobj(readobj: str, *flags: str, path: str) -> str:
    res = subprocess.run([readobj, *flags, path], check=False, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"llvm-readobj failed ({res.returncode}) on {path}:\n{res.stderr}")
    return res.stdout


def _audit_pe_headers(
    path: Path,
    *,
    expect_machine: int,
    expect_magic: int,
    expect_dll: bool,
    require_pdata: bool,
) -> None:
    data = path.read_bytes()
    if len(data) < 0x100 or data[:2] != b"MZ":
        raise AssertionError(f"{path}: missing MZ DOS header")
    pe_off: int = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_off : pe_off + 4] != b"PE\x00\x00":
        raise AssertionError(f"{path}: missing PE signature")

    coff_off = pe_off + 4
    machine, _, _, _, _, _, characteristics = struct.unpack_from("<HHIIIHH", data, coff_off)
    if machine != expect_machine:
        raise AssertionError(f"{path}: expected machine 0x{expect_machine:x}, got 0x{machine:x}")
    is_dll = (characteristics & 0x2000) != 0
    if is_dll != expect_dll:
        raise AssertionError(f"{path}: IMAGE_FILE_DLL={is_dll}, expected {expect_dll}")

    opt_off = coff_off + 20
    magic: int = struct.unpack_from("<H", data, opt_off)[0]
    if magic != expect_magic:
        raise AssertionError(f"{path}: expected magic 0x{expect_magic:x}, got 0x{magic:x}")
    entry_rva: int = struct.unpack_from("<I", data, opt_off + 16)[0]
    if entry_rva == 0:
        raise AssertionError(f"{path}: AddressOfEntryPoint must be non-zero")

    if not expect_dll:
        subsystem: int = struct.unpack_from("<H", data, opt_off + 68)[0]
        if subsystem != 3:
            raise AssertionError(
                f"{path}: expected IMAGE_SUBSYSTEM_WINDOWS_CUI (3), got {subsystem}"
            )
        dd_off = opt_off + (112 if expect_magic == 0x20B else 96)
        rsrc_rva, rsrc_size = struct.unpack_from("<II", data, dd_off + 2 * 8)
        if rsrc_rva == 0 or rsrc_size == 0:
            raise AssertionError(f"{path}: missing ResourceTable DataDirectory")
        if require_pdata:
            exc_rva, exc_size = struct.unpack_from("<II", data, dd_off + 3 * 8)
            if exc_rva == 0 or exc_size == 0:
                raise AssertionError(f"{path}: missing x64 ExceptionTable (.pdata)")


def _audit_testdll(readobj: str, dll_path: Path, *, expect_machine: int, expect_magic: int) -> None:
    _audit_pe_headers(
        dll_path,
        expect_machine=expect_machine,
        expect_magic=expect_magic,
        expect_dll=True,
        require_pdata=False,
    )
    exports_out = _run_readobj(readobj, "--coff-exports", path=str(dll_path))
    actual_exports = set(re.findall(r"^\s*Name:\s*(\S+)\s*$", exports_out, flags=re.MULTILINE))
    if actual_exports != _EXPECTED_TESTDLL_EXPORTS:
        raise AssertionError(
            f"{dll_path}: exports {sorted(actual_exports)} != {sorted(_EXPECTED_TESTDLL_EXPORTS)}"
        )


def _audit_ntdll_exe(
    readobj: str,
    exe_path: Path,
    *,
    expect_machine: int,
    expect_magic: int,
    require_pdata: bool,
) -> None:
    _audit_pe_headers(
        exe_path,
        expect_machine=expect_machine,
        expect_magic=expect_magic,
        expect_dll=False,
        require_pdata=require_pdata,
    )
    imports_out = _run_readobj(readobj, "--coff-imports", path=str(exe_path))
    imported_dlls = {
        m.lower() for m in re.findall(r"^\s*Name:\s*(\S+)\s*$", imports_out, flags=re.MULTILINE)
    }
    if not imported_dlls:
        raise AssertionError(f"{exe_path}: empty import table")
    unexpected = sorted(imported_dlls - _ALLOWED_IMPORTS)
    if unexpected:
        raise AssertionError(
            f"{exe_path}: unexpected imported DLLs {unexpected}; allowed={sorted(_ALLOWED_IMPORTS)}"
        )
    if not {"kernel32.dll", "ntdll.dll", "msvcrt.dll"}.issubset(imported_dlls):
        raise AssertionError(
            f"{exe_path}: missing core Wine/Win32 imports in {sorted(imported_dlls)}"
        )

    rsrc_out = _run_readobj(readobj, "--coff-resources", path=str(exe_path))
    if "Type: TESTDLL" not in rsrc_out or "Name: TESTDLL.DLL" not in rsrc_out:
        raise AssertionError(f"{exe_path}: missing embedded TESTDLL/TESTDLL.DLL PE resource")


def _audit_known_manifest(known_path: Path) -> None:
    data = json.loads(known_path.read_text(encoding="utf-8"))
    if tuple(data.get("modules", [])) != _EXPECTED_MODULES:
        raise AssertionError(f"{known_path}: modules must be {list(_EXPECTED_MODULES)}")
    timeout_sec = data.get("timeout_sec")
    if not isinstance(timeout_sec, int) or timeout_sec <= 0:
        raise AssertionError(f"{known_path}: timeout_sec must be a positive integer")
    skip_patterns = data.get("known_skip_patterns")
    if not isinstance(skip_patterns, dict):
        raise AssertionError(f"{known_path}: known_skip_patterns must be an object")
    for mod in _EXPECTED_MODULES:
        pats = skip_patterns.get(mod)
        if not isinstance(pats, list):
            raise AssertionError(f"{known_path}: missing known_skip_patterns[{mod!r}]")
        for pat in pats:
            re.compile(pat)

    blocked = data.get("known_blocked_upstream", {})
    if not isinstance(blocked, dict):
        raise AssertionError(f"{known_path}: known_blocked_upstream must be an object")
    for mod, entry in blocked.items():
        if mod not in _EXPECTED_MODULES or not isinstance(entry, dict):
            raise AssertionError(f"{known_path}: invalid known_blocked_upstream[{mod!r}]")
        arches = entry.get("arches")
        expected_rc = entry.get("expected_rc")
        max_unknown = entry.get("max_unknown_failures")
        reason = entry.get("reason")
        if (
            not isinstance(arches, list)
            or not arches
            or not set(arches).issubset({"x64", "x86"})
            or not isinstance(expected_rc, int)
            or isinstance(expected_rc, bool)
            or not (1 <= expected_rc <= 255)
            or expected_rc == 124
            or not isinstance(max_unknown, int)
            or isinstance(max_unknown, bool)
            or max_unknown < 0
            or not isinstance(reason, str)
            or not reason.strip()
        ):
            raise AssertionError(f"{known_path}: invalid blocked entry for {mod!r}")

    known_failures = data.get("known_failures")
    if not isinstance(known_failures, dict) or set(known_failures.keys()) != {"x64", "x86"}:
        raise AssertionError(f"{known_path}: known_failures must have exact keys x64 and x86")
    for arch, mod_map in known_failures.items():
        if not isinstance(mod_map, dict):
            raise AssertionError(f"{known_path}: known_failures[{arch!r}] must be an object")
        for mod, rules in mod_map.items():
            if mod not in _EXPECTED_MODULES or not isinstance(rules, list):
                raise AssertionError(f"{known_path}: invalid known_failures[{arch!r}][{mod!r}]")
            prefix = f"^{mod}\\.c:"
            for idx, rule in enumerate(rules):
                if not isinstance(rule, dict):
                    raise AssertionError(f"{known_path}: rule {arch}/{mod}[{idx}] must be object")
                pat = rule.get("pattern")
                max_count = rule.get("max_count")
                reason = rule.get("reason")
                if (
                    not isinstance(pat, str)
                    or not pat.startswith(prefix)
                    or not pat.endswith("$")
                    or ".*" in pat
                    or ".+" in pat
                ):
                    raise AssertionError(
                        f"{known_path}: rule {arch}/{mod}[{idx}] must be anchored to "
                        f"{prefix}...$ without catch-all wildcards, got {pat!r}"
                    )
                re.compile(pat)
                if not isinstance(max_count, int) or isinstance(max_count, bool) or max_count <= 0:
                    raise AssertionError(
                        f"{known_path}: rule {arch}/{mod}[{idx}] max_count must be positive int"
                    )
                if not isinstance(reason, str) or not reason.strip():
                    raise AssertionError(
                        f"{known_path}: rule {arch}/{mod}[{idx}] must include non-empty reason"
                    )


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description="Audit cross-built Wine ntdll_test PEs.")
    parser.add_argument("--readobj", required=True)
    parser.add_argument("--x64", required=True)
    parser.add_argument("--x86", required=True)
    parser.add_argument("--testdll-x64", required=True)
    parser.add_argument("--testdll-x86", required=True)
    parser.add_argument("--known", required=True)
    args = parser.parse_args(argv)

    _audit_testdll(args.readobj, Path(args.testdll_x64), expect_machine=0x8664, expect_magic=0x20B)
    _audit_testdll(args.readobj, Path(args.testdll_x86), expect_machine=0x14C, expect_magic=0x10B)
    _audit_ntdll_exe(
        args.readobj,
        Path(args.x64),
        expect_machine=0x8664,
        expect_magic=0x20B,
        require_pdata=True,
    )
    _audit_ntdll_exe(
        args.readobj,
        Path(args.x86),
        expect_machine=0x14C,
        expect_magic=0x10B,
        require_pdata=False,
    )
    _audit_known_manifest(Path(args.known))
    print(
        "OK: Wine 11.16 ntdll_test x64/x86 PEs, embedded TESTDLL resources, and known manifest verified."
    )


if __name__ == "__main__":
    main(sys.argv[1:])
