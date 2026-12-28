"""Audits Android and Linux guest ELF binaries using llvm-readelf and llvm-nm."""

from __future__ import annotations

import json
import os
import re
import struct
import subprocess
import sys
from collections.abc import Mapping, Sequence
from typing import IO, Any

ELF_PAGE_SIZE = 0x4000
EROFS_SUPERBLOCK_OFFSET = 1024
EROFS_HEADER_READ_SIZE = EROFS_SUPERBLOCK_OFFSET + 16
EROFS_ELF_HEADER_READ_SIZE = ELF_PAGE_SIZE + EROFS_HEADER_READ_SIZE
_EROFS_MAGIC = 0xE0F5E1E2
_EROFS_BLKSIZE_BITS_16K = 14
_MAX_PHDR_BYTES = 16 * 1024 * 1024
_STREAM_SKIP_CHUNK = 64 * 1024


def run_tool(args: Sequence[str]) -> str:
    res = subprocess.run(args, check=False, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"command failed ({res.returncode}): {' '.join(args)}\n{res.stderr}")
    return res.stdout


def collect_defined_symbols(nm_bin: str, elf_path: str) -> set[str]:
    out = run_tool([nm_bin, "-D", "--defined-only", "--format=posix", elf_path])
    syms: set[str] = set()
    for raw_line in out.splitlines():
        line = raw_line.strip()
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


def _check_elf64_phdrs(name: str, phdr_bytes: bytes, e_phentsize: int, e_phnum: int) -> None:
    if e_phnum == 0:
        raise ValueError(f"{name}: no PT_LOAD segments")
    if e_phentsize < 56 or len(phdr_bytes) < e_phentsize * e_phnum:
        raise ValueError(f"{name}: truncated ELF64 program header table")
    loads = 0
    for i in range(e_phnum):
        p_type, _, p_offset, p_vaddr, _, _, _, p_align = struct.unpack_from(
            "<IIQQQQQQ", phdr_bytes, i * e_phentsize
        )
        if p_type == 1:
            loads += 1
            if p_align < 0x4000 or (p_align % 0x4000) != 0:
                raise ValueError(
                    f"{name}: PT_LOAD #{loads} has p_align=0x{p_align:x} "
                    "(< 0x4000 or not 16 KB aligned)"
                )
            if (p_offset % 0x4000) != (p_vaddr % 0x4000):
                raise ValueError(
                    f"{name}: PT_LOAD #{loads} violates 16 KB congruence: "
                    f"p_offset=0x{p_offset:x}, p_vaddr=0x{p_vaddr:x}"
                )
    if loads == 0:
        raise ValueError(f"{name}: no PT_LOAD segments")


def _align_up(value: int, align: int) -> int:
    return (value + align - 1) & ~(align - 1)


def _read_exact_stream(fh: IO[bytes], size: int) -> bytes:
    chunks: list[bytes] = []
    remaining = size
    while remaining > 0:
        chunk = fh.read(remaining)
        if not chunk:
            break
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def _skip_stream(fh: IO[bytes], count: int, name: str) -> None:
    remaining = count
    while remaining > 0:
        step = min(remaining, _STREAM_SKIP_CHUNK)
        chunk = fh.read(step)
        if not chunk:
            raise ValueError(f"{name}: unexpected EOF while skipping {count} bytes")
        remaining -= len(chunk)


def verify_16kb_alignment_stream(name: str, fh: IO[bytes]) -> None:
    """Validates 16 KiB PT_LOAD alignment on a forward-only stream (ZipExtFile-safe)."""
    hdr = _read_exact_stream(fh, 64)
    if len(hdr) < 64 or hdr[:4] != b"\x7fELF" or hdr[4] != 2:
        raise ValueError(f"Not an ELF64 binary: {name}")
    e_phoff: int = struct.unpack_from("<Q", hdr, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", hdr, 54)
    phdr_len = e_phentsize * e_phnum
    if e_phoff < 64 or phdr_len > _MAX_PHDR_BYTES:
        raise ValueError(
            f"{name}: invalid ELF64 program header table (e_phoff=0x{e_phoff:x}, size={phdr_len})"
        )
    if e_phoff > 64:
        _skip_stream(fh, e_phoff - 64, name)
    phdr_bytes = _read_exact_stream(fh, phdr_len)
    _check_elf64_phdrs(name, phdr_bytes, e_phentsize, e_phnum)


def _check_erofs_superblock_16k(name: str, hdr: bytes) -> None:
    if len(hdr) < EROFS_HEADER_READ_SIZE:
        raise ValueError(f"{name}: truncated EROFS header ({len(hdr)} bytes)")
    magic: int = struct.unpack_from("<I", hdr, EROFS_SUPERBLOCK_OFFSET)[0]
    if magic != _EROFS_MAGIC:
        raise ValueError(f"{name}: invalid EROFS magic 0x{magic:x} (want 0xe0f5e1e2)")
    blkszbits = hdr[EROFS_SUPERBLOCK_OFFSET + 12]
    if blkszbits != _EROFS_BLKSIZE_BITS_16K:
        raise ValueError(f"{name}: EROFS blkszbits={blkszbits}, want 14 (16 KiB)")


def parse_erofs_elf_header_stream(
    name: str,
    fh: IO[bytes],
    file_size: int,
    *,
    note_name: bytes,
    note_type: int,
    note_version: int = 1,
) -> tuple[int, int]:
    """Validates a 16 KiB-wrapped EROFS ELF64 .so from a forward-only stream.

    Reads at most EROFS_ELF_HEADER_READ_SIZE (17424) bytes and returns
    (payload_offset, payload_size).
    """
    expected_note_name = note_name if note_name.endswith(b"\x00") else note_name + b"\x00"
    note_label = expected_note_name[:-1].decode("ascii", errors="replace")
    if file_size < EROFS_ELF_HEADER_READ_SIZE:
        raise ValueError(f"{name}: truncated EROFS ELF64 wrapper ({file_size} bytes)")
    buf = _read_exact_stream(fh, EROFS_ELF_HEADER_READ_SIZE)
    if len(buf) < EROFS_ELF_HEADER_READ_SIZE:
        raise ValueError(f"{name}: short read on EROFS ELF64 wrapper ({len(buf)} bytes)")
    if buf[:4] != b"\x7fELF" or buf[4] != 2 or buf[5] != 1:
        raise ValueError(f"{name}: not a little-endian ELF64 binary")

    e_type, e_machine = struct.unpack_from("<HH", buf, 16)
    if e_type != 3 or e_machine != 183:
        raise ValueError(
            f"{name}: expected ET_DYN/EM_AARCH64 (3/183), got e_type={e_type}, e_machine={e_machine}"
        )
    e_phoff, e_shoff = struct.unpack_from("<QQ", buf, 32)
    e_phentsize, e_phnum, e_shentsize, e_shnum = struct.unpack_from("<HHHH", buf, 54)
    ph_end = e_phoff + e_phentsize * e_phnum
    if e_phoff < 64 or e_phentsize < 56 or ph_end > ELF_PAGE_SIZE:
        raise ValueError(f"{name}: ELF64 program headers must fit within [0..0x4000)")
    if e_shnum > 0 and (
        e_shoff < 64 or e_shentsize < 64 or e_shoff + e_shentsize * e_shnum > ELF_PAGE_SIZE
    ):
        raise ValueError(f"{name}: ELF64 section headers must fit within [0..0x4000)")

    _check_elf64_phdrs(name, buf[e_phoff:ph_end], e_phentsize, e_phnum)

    matched_note: tuple[int, int] | None = None
    for i in range(e_phnum):
        p_type, p_flags, p_offset, _, _, p_filesz, p_memsz, p_align = struct.unpack_from(
            "<IIQQQQQQ", buf, e_phoff + i * e_phentsize
        )
        if p_type == 1:
            if p_flags != 4:
                raise ValueError(f"{name}: PT_LOAD must be read-only PF_R (4), got 0x{p_flags:x}")
            if p_filesz != file_size or p_memsz != file_size:
                raise ValueError(
                    f"{name}: PT_LOAD size (filesz={p_filesz}, memsz={p_memsz}) != file_size ({file_size})"
                )
        elif p_type == 4:
            note_end = p_offset + p_filesz
            if note_end > ELF_PAGE_SIZE:
                raise ValueError(f"{name}: PT_NOTE exceeds 16 KiB header")
            note_align = 8 if p_align == 8 else 4
            pos = p_offset
            while pos + 12 <= note_end:
                n_namesz, n_descsz, n_type = struct.unpack_from("<III", buf, pos)
                name_off = pos + 12
                name_end = name_off + n_namesz
                desc_off = name_off + _align_up(n_namesz, note_align)
                desc_end = desc_off + n_descsz
                next_pos = desc_off + _align_up(n_descsz, note_align)
                if desc_end > note_end:
                    raise ValueError(f"{name}: truncated PT_NOTE entry")
                note_name_raw = buf[name_off:name_end]
                if note_name_raw == expected_note_name and n_type == note_type:
                    if matched_note is not None:
                        raise ValueError(f"{name}: duplicate {note_label} PT_NOTE entry")
                    if n_descsz != 24:
                        raise ValueError(f"{name}: {note_label} note n_descsz={n_descsz}, want 24")
                    version, block_size, payload_offset, payload_size = struct.unpack_from(
                        "<IIQQ", buf, desc_off
                    )
                    if version != note_version:
                        raise ValueError(f"{name}: unsupported {note_label} version {version}")
                    if block_size != ELF_PAGE_SIZE:
                        raise ValueError(
                            f"{name}: {note_label} block_size={block_size}, want 16384"
                        )
                    if payload_offset != ELF_PAGE_SIZE:
                        raise ValueError(
                            f"{name}: {note_label} payload_offset=0x{payload_offset:x}, want 0x4000"
                        )
                    if (
                        payload_size < EROFS_HEADER_READ_SIZE
                        or payload_offset + payload_size != file_size
                    ):
                        raise ValueError(
                            f"{name}: {note_label} payload_offset(0x{payload_offset:x}) + "
                            f"payload_size({payload_size}) != file_size({file_size})"
                        )
                    matched_note = (payload_offset, payload_size)
                pos = next_pos

    if matched_note is None:
        raise ValueError(f"{name}: missing {note_label} PT_NOTE descriptor")

    _check_erofs_superblock_16k(name, buf[ELF_PAGE_SIZE:EROFS_ELF_HEADER_READ_SIZE])
    return matched_note


def verify_16kb_alignment(elf: str) -> None:
    try:
        with open(elf, "rb") as f:
            verify_16kb_alignment_stream(elf, f)
    except ValueError as exc:
        raise RuntimeError(str(exc)) from exc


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

    verify_16kb_alignment(elf)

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
        providers: list[str] = []
        if lib in extra_providers and os.path.isfile(extra_providers[lib]):
            providers.append(extra_providers[lib])
        stub_path = os.path.join(stubs_dir, lib)
        if os.path.isfile(stub_path):
            providers.append(stub_path)
        if not providers:
            raise RuntimeError(
                f"{elf} needs {lib}, absent from Android API {api_level} stubs ({stubs_dir}) and extra providers"
            )
        for provider in providers:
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
