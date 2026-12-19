"""Audits Android and Linux guest ELF binaries using llvm-readelf and llvm-nm."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from collections.abc import Mapping, Sequence
from typing import Any


def run_tool(args: Sequence[str]) -> str:
    res = subprocess.run(args, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"command failed ({res.returncode}): {' '.join(args)}\n{res.stderr}")
    return res.stdout


def collect_defined_symbols(nm_bin: str, elf_path: str) -> set[str]:
    out = run_tool([nm_bin, "-D", "--defined-only", "--format=posix", elf_path])
    syms: set[str] = set()
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        sym = line.split()[0]
        if "@@" in sym:
            syms.add(sym.split("@@", 1)[0])
            syms.add(sym.replace("@@", "@", 1))
        syms.add(sym)
    return syms


def read_exported_symbols(readelf_bin: str, elf_path: str) -> set[str]:
    out = run_tool([readelf_bin, "--dyn-syms", "-W", elf_path])
    syms: set[str] = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) < 8:
            continue
        bind, vis, ndx, name = parts[4], parts[5], parts[6], parts[7]
        if ndx != "UND" and bind in ("GLOBAL", "WEAK") and vis == "DEFAULT":
            syms.add(name.split("@")[0])
    return syms


def verify_16kb_alignment(readelf_bin: str, elf: str) -> None:
    phdrs = run_tool([readelf_bin, "-lW", elf])
    load_count = 0
    for line in phdrs.splitlines():
        parts = line.split()
        if not parts or parts[0] != "LOAD":
            continue
        load_count += 1
        # Format: LOAD Offset VirtAddr PhysAddr FileSiz MemSiz Flg... Align
        offset = int(parts[1], 16)
        vaddr = int(parts[2], 16)
        align = int(parts[-1], 16)
        if align < 0x4000 or (align % 0x4000) != 0:
            raise RuntimeError(
                f"{elf} PT_LOAD segment #{load_count} has p_align=0x{align:x} (< 0x4000; not 16 KB page-aligned)"
            )
        if (vaddr % 0x4000) != (offset % 0x4000):
            raise RuntimeError(
                f"{elf} PT_LOAD segment #{load_count} violates 16 KB congruence: "
                f"vaddr=0x{vaddr:x}, offset=0x{offset:x}"
            )
    if load_count == 0:
        raise RuntimeError(f"{elf} has no PT_LOAD segments")


def verify_no_static_tls(readelf_bin: str, elf: str, dynamic: str) -> None:
    # Android API 29+ uses native ELF TLS; Bionic's dlopen rejects initial-exec TLS
    # (DF_STATIC_TLS / R_AARCH64_TLS_TPREL64) in APK shared libraries.
    if re.search(r"\(FLAGS\)\s+.*\bSTATIC_TLS\b", dynamic):
        raise RuntimeError(
            f"{elf} sets DF_STATIC_TLS (initial-exec TLS), which Android Bionic dlopen rejects"
        )
    relocs = run_tool([readelf_bin, "-rW", elf])
    if "R_AARCH64_TLS_TPREL64" in relocs:
        raise RuntimeError(
            f"{elf} contains R_AARCH64_TLS_TPREL64 (initial-exec TLS), incompatible with Android dlopen"
        )


def audit_android_api(readelf_bin: str, nm_bin: str, spec: Mapping[str, Any]) -> None:
    elf = spec["elf"]
    stubs_dir = spec["stubs_dir"]
    extra_providers = spec.get("extra_providers", {})
    api_level = spec["api_level"]

    verify_16kb_alignment(readelf_bin, elf)

    dynamic = run_tool([readelf_bin, "-d", elf])
    verify_no_static_tls(readelf_bin, elf, dynamic)
    expected_soname = spec.get("expected_soname", "")
    if expected_soname:
        sonames = re.findall(r"\(SONAME\)[^\n]*\[([^\]]+)\]", dynamic)
        if sonames != [expected_soname]:
            raise RuntimeError(f"{elf} DT_SONAME is {sonames!r}, expected [{expected_soname!r}]")
    needed = re.findall(r"Shared library: \[([^\]]+)\]", dynamic)

    available: set[str] = set()
    for lib in needed:
        if lib in extra_providers:
            provider = extra_providers[lib]
        else:
            provider = os.path.join(stubs_dir, lib)
        if not os.path.isfile(provider):
            raise RuntimeError(
                f"{elf} needs {lib}, absent from Android API {api_level} stubs ({stubs_dir}) and extra providers"
            )
        available |= collect_defined_symbols(nm_bin, provider)

    imports_out = run_tool([nm_bin, "-D", "--undefined-only", "--format=posix", elf])
    allow_weak = spec.get("allow_weak_undefined", True)
    for line in imports_out.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        sym, sym_type = parts[0], parts[1]
        if allow_weak and sym_type == "w":
            continue
        if sym not in available:
            raise RuntimeError(
                f"{elf} imports {sym}, absent from Android API {api_level} stubs and providers ({needed})"
            )

    required_exports = spec.get("required_exports", [])
    if required_exports:
        defined = collect_defined_symbols(nm_bin, elf)
        missing = [s for s in required_exports if s not in defined]
        if missing:
            raise RuntimeError(f"{elf} missing required exports: {', '.join(missing)}")


def audit_guest_elf(readelf_bin: str, spec: Mapping[str, Any]) -> str:
    elf = spec["elf"]
    expected_machine = spec.get("expected_machine", "AArch64")

    hdr = run_tool([readelf_bin, "-h", elf])
    if "ELF64" not in hdr or expected_machine not in hdr:
        raise RuntimeError(f"{elf} is not an {expected_machine} ELF64 binary")

    expected_interp = spec.get("expected_interp", "")
    if expected_interp:
        phdrs = run_tool([readelf_bin, "-lW", elf])
        match = re.search(r"\[Requesting program interpreter:\s*([^\]]+)\]", phdrs)
        if not match:
            raise RuntimeError(f"{elf} missing PT_INTERP program header")
        actual_interp = match.group(1).strip()
        if actual_interp != expected_interp:
            raise RuntimeError(
                f"{elf} PT_INTERP is {actual_interp!r}, expected {expected_interp!r}"
            )

    dynamic = run_tool([readelf_bin, "-d", elf])
    expected_soname = spec.get("expected_soname", "")
    if expected_soname:
        sonames = re.findall(r"\(SONAME\)[^\n]*\[([^\]]+)\]", dynamic)
        if sonames != [expected_soname]:
            raise RuntimeError(f"{elf} DT_SONAME is {sonames!r}, expected [{expected_soname!r}]")
    if spec.get("forbid_runpath", True) and "(RUNPATH)" in dynamic:
        raise RuntimeError(f"{elf} unexpectedly uses DT_RUNPATH instead of DT_RPATH:\n{dynamic}")
    if spec.get("forbid_static_tls", False) and re.search(r"\(FLAGS\)\s+.*\bSTATIC_TLS\b", dynamic):
        raise RuntimeError(
            f"{elf} sets DF_STATIC_TLS, which breaks dlopen() under glibc:\n{dynamic}"
        )

    rpaths = re.findall(r"\(RPATH\)[^\n]*\[([^\]]+)\]", dynamic)
    expected_rpath = spec.get("expected_rpath", "")
    if expected_rpath and rpaths != [expected_rpath]:
        raise RuntimeError(f"{elf} DT_RPATH is {rpaths!r}, expected [{expected_rpath!r}]")
    expected_rpath_pattern = spec.get("expected_rpath_pattern", "")
    if expected_rpath_pattern and not any(re.fullmatch(expected_rpath_pattern, r) for r in rpaths):
        raise RuntimeError(
            f"{elf} missing expected DT_RPATH matching [{expected_rpath_pattern}]:\n{dynamic}"
        )

    forbidden_prefixes = spec.get("forbidden_needed_prefixes", [])
    if forbidden_prefixes:
        needed = re.findall(r"Shared library: \[([^\]]+)\]", dynamic)
        for lib in needed:
            if any(lib.startswith(pfx) for pfx in forbidden_prefixes):
                raise RuntimeError(f"{elf} has forbidden DT_NEEDED library: {lib}")

    max_glibc_minor = spec.get("max_glibc_minor", 0)
    if max_glibc_minor:
        ver = run_tool([readelf_bin, "--version-info", elf])
        for match in re.finditer(r"GLIBC_2\.([0-9]+)", ver):
            minor = int(match.group(1))
            if minor > max_glibc_minor:
                raise RuntimeError(
                    f"{elf} requires unsupported glibc symbol version GLIBC_2.{minor} "
                    f"(> GLIBC_2.{max_glibc_minor})"
                )
    return dynamic


def main() -> None:
    if len(sys.argv) < 2:
        raise RuntimeError("usage: elf_audit.py <android|guest> ...")
    mode = sys.argv[1]
    if mode == "android":
        readelf_bin, nm_bin, spec_path, stamp_path = sys.argv[2:6]
        with open(spec_path, encoding="utf-8") as f:
            spec = json.load(f)
        audit_android_api(readelf_bin, nm_bin, spec)
    elif mode == "guest":
        readelf_bin, spec_path, stamp_path = sys.argv[2:5]
        with open(spec_path, encoding="utf-8") as f:
            spec = json.load(f)
        audit_guest_elf(readelf_bin, spec)
    else:
        raise RuntimeError(f"unknown elf_audit mode: {mode!r}")

    with open(stamp_path, "w", encoding="utf-8") as f:
        f.write("OK\n")


if __name__ == "__main__":
    main()
