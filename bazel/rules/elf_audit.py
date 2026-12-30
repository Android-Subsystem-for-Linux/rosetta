"""Audits Android and Linux guest ELF binaries in pure Python using pyelftools."""

from __future__ import annotations

import io
import json
import os
import re
import struct
import sys
from collections.abc import Mapping
from dataclasses import dataclass
from typing import IO, Any

from elftools.common.exceptions import ELFError
from elftools.common.utils import struct_parse
from elftools.elf.constants import P_FLAGS
from elftools.elf.dynamic import Dynamic, DynamicSection, DynamicSegment
from elftools.elf.elffile import ELFFile
from elftools.elf.enums import ENUM_NOTE_N_TYPE, ENUM_RELOC_TYPE_AARCH64
from elftools.elf.gnuversions import GNUVerDefSection, GNUVerNeedSection, GNUVerSymSection
from elftools.elf.relocation import RelocationSection
from elftools.elf.sections import NoteSection, SymbolTableSection
from elftools.elf.segments import InterpSegment, NoteSegment

ELF_PAGE_SIZE = 0x4000
EROFS_SUPERBLOCK_OFFSET = 1024
EROFS_HEADER_READ_SIZE = EROFS_SUPERBLOCK_OFFSET + 16
EROFS_ELF_HEADER_READ_SIZE = ELF_PAGE_SIZE + EROFS_HEADER_READ_SIZE
_EROFS_MAGIC = 0xE0F5E1E2
_EROFS_BLKSIZE_BITS_16K = 14
_MAX_PHDR_BYTES = 16 * 1024 * 1024
_STREAM_SKIP_CHUNK = 64 * 1024

_DF_STATIC_TLS = 0x10
_R_AARCH64_JUMP_SLOT = int(ENUM_RELOC_TYPE_AARCH64["R_AARCH64_JUMP_SLOT"])
_R_AARCH64_TLS_TPREL64 = int(ENUM_RELOC_TYPE_AARCH64["R_AARCH64_TLS_TPREL64"])
_GLIBC_VER_RE = re.compile(r"^GLIBC_2\.([0-9]+)(?:\.[0-9]+)*$")

_MACHINE_ALIASES: dict[str, str] = {
    "AArch64": "EM_AARCH64",
    "EM_AARCH64": "EM_AARCH64",
    "X86-64": "EM_X86_64",
    "AMD x86-64": "EM_X86_64",
    "EM_X86_64": "EM_X86_64",
    "ARM": "EM_ARM",
    "EM_ARM": "EM_ARM",
    "Intel 80386": "EM_386",
    "EM_386": "EM_386",
}


@dataclass(frozen=True)
class _DynamicInfo:
    sonames: tuple[str, ...]
    needed: tuple[str, ...]
    rpaths: tuple[str, ...]
    runpaths: tuple[str, ...]
    has_static_tls: bool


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


def _check_pt_load_16kb(
    name: str, load_idx: int, p_offset: int, p_vaddr: int, p_align: int
) -> None:
    if p_align < ELF_PAGE_SIZE or (p_align % ELF_PAGE_SIZE) != 0:
        raise ValueError(
            f"{name}: PT_LOAD #{load_idx} has p_align=0x{p_align:x} (< 0x4000 or not 16 KB aligned)"
        )
    if (p_offset % ELF_PAGE_SIZE) != (p_vaddr % ELF_PAGE_SIZE):
        raise ValueError(
            f"{name}: PT_LOAD #{load_idx} violates 16 KB congruence: "
            f"p_offset=0x{p_offset:x}, p_vaddr=0x{p_vaddr:x}"
        )


def verify_16kb_alignment_stream(name: str, fh: IO[bytes]) -> None:
    """Validates 16 KiB PT_LOAD alignment on a forward-only stream (ZipExtFile-safe)."""
    hdr = _read_exact_stream(fh, 64)
    if len(hdr) < 64:
        raise ValueError(f"Not an ELF64 binary: {name}")
    try:
        ef = ELFFile(io.BytesIO(hdr))
    except ELFError as exc:
        raise ValueError(f"Not an ELF64 binary: {name}") from exc
    if ef.elfclass != 64:
        raise ValueError(f"Not an ELF64 binary: {name}")

    e_phoff = int(ef.header["e_phoff"])
    e_phentsize = int(ef.header["e_phentsize"])
    e_phnum = int(ef.header["e_phnum"])
    phdr_len = e_phentsize * e_phnum
    if e_phoff < 64 or phdr_len > _MAX_PHDR_BYTES:
        raise ValueError(
            f"{name}: invalid ELF64 program header table (e_phoff=0x{e_phoff:x}, size={phdr_len})"
        )
    if e_phnum == 0:
        raise ValueError(f"{name}: no PT_LOAD segments")
    if e_phentsize < 56:
        raise ValueError(f"{name}: truncated ELF64 program header table")

    if e_phoff > 64:
        _skip_stream(fh, e_phoff - 64, name)
    phdr_bytes = _read_exact_stream(fh, phdr_len)
    if len(phdr_bytes) < phdr_len:
        raise ValueError(f"{name}: truncated ELF64 program header table")

    phdr_stream = io.BytesIO(phdr_bytes)
    loads = 0
    for i in range(e_phnum):
        try:
            phdr = struct_parse(ef.structs.Elf_Phdr, phdr_stream, stream_pos=i * e_phentsize)
        except ELFError as exc:
            raise ValueError(f"{name}: truncated ELF64 program header table") from exc
        if phdr["p_type"] == "PT_LOAD":
            loads += 1
            _check_pt_load_16kb(
                name,
                loads,
                int(phdr["p_offset"]),
                int(phdr["p_vaddr"]),
                int(phdr["p_align"]),
            )
    if loads == 0:
        raise ValueError(f"{name}: no PT_LOAD segments")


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

    try:
        ef = ELFFile(io.BytesIO(buf))
    except ELFError as exc:
        raise ValueError(f"{name}: not a little-endian ELF64 binary") from exc
    if ef.elfclass != 64 or not ef.little_endian:
        raise ValueError(f"{name}: not a little-endian ELF64 binary")

    e_type = ef.header["e_type"]
    e_machine = ef.header["e_machine"]
    if e_type != "ET_DYN" or e_machine != "EM_AARCH64":
        raise ValueError(
            f"{name}: expected ET_DYN/EM_AARCH64, got e_type={e_type!r}, e_machine={e_machine!r}"
        )

    e_phoff = int(ef.header["e_phoff"])
    e_shoff = int(ef.header["e_shoff"])
    e_phentsize = int(ef.header["e_phentsize"])
    e_phnum = int(ef.header["e_phnum"])
    e_shentsize = int(ef.header["e_shentsize"])
    e_shnum = int(ef.header["e_shnum"])
    ph_end = e_phoff + e_phentsize * e_phnum
    if e_phoff < 64 or e_phentsize < 56 or ph_end > ELF_PAGE_SIZE:
        raise ValueError(f"{name}: ELF64 program headers must fit within [0..0x4000)")
    if e_shnum > 0 and (
        e_shoff < 64 or e_shentsize < 64 or e_shoff + e_shentsize * e_shnum > ELF_PAGE_SIZE
    ):
        raise ValueError(f"{name}: ELF64 section headers must fit within [0..0x4000)")

    loads = 0
    matched_note: tuple[int, int] | None = None
    for seg in ef.iter_segments():
        p_type = seg["p_type"]
        if p_type == "PT_LOAD":
            loads += 1
            _check_pt_load_16kb(
                name,
                loads,
                int(seg["p_offset"]),
                int(seg["p_vaddr"]),
                int(seg["p_align"]),
            )
            p_flags = int(seg["p_flags"])
            if p_flags != P_FLAGS.PF_R:
                raise ValueError(f"{name}: PT_LOAD must be read-only PF_R (4), got 0x{p_flags:x}")
            p_filesz = int(seg["p_filesz"])
            p_memsz = int(seg["p_memsz"])
            if p_filesz != file_size or p_memsz != file_size:
                raise ValueError(
                    f"{name}: PT_LOAD size (filesz={p_filesz}, memsz={p_memsz}) "
                    f"!= file_size ({file_size})"
                )
        elif isinstance(seg, NoteSegment):
            note_end = int(seg["p_offset"]) + int(seg["p_filesz"])
            if note_end > ELF_PAGE_SIZE:
                raise ValueError(f"{name}: PT_NOTE exceeds 16 KiB header")
            try:
                notes = list(seg.iter_notes())
            except ELFError as exc:
                raise ValueError(f"{name}: truncated PT_NOTE entry") from exc
            for note in notes:
                n_offset = int(note["n_offset"])
                n_namesz = int(note["n_namesz"])
                n_descsz = int(note["n_descsz"])
                desc_end = n_offset + 12 + _align_up(n_namesz, 4) + n_descsz
                if desc_end > note_end:
                    raise ValueError(f"{name}: truncated PT_NOTE entry")
                raw_n_type: object = note["n_type"]
                actual_n_type: object = (
                    ENUM_NOTE_N_TYPE.get(raw_n_type, raw_n_type)
                    if isinstance(raw_n_type, str)
                    else raw_n_type
                )
                if (
                    note["n_name"] == note_label
                    and n_namesz == len(expected_note_name)
                    and actual_n_type == note_type
                ):
                    if matched_note is not None:
                        raise ValueError(f"{name}: duplicate {note_label} PT_NOTE entry")
                    if n_descsz != 24:
                        raise ValueError(f"{name}: {note_label} note n_descsz={n_descsz}, want 24")
                    desc_data = bytes(note["n_descdata"])
                    if len(desc_data) != 24:
                        raise ValueError(f"{name}: truncated PT_NOTE entry")
                    version, block_size, payload_offset, payload_size = struct.unpack_from(
                        "<IIQQ", desc_data, 0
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
                    matched_note = (int(payload_offset), int(payload_size))

    if loads == 0:
        raise ValueError(f"{name}: no PT_LOAD segments")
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


def _get_dynamic_table(ef: ELFFile) -> Dynamic | None:
    for sec in ef.iter_sections():
        if isinstance(sec, DynamicSection):
            return sec
    for seg in ef.iter_segments():
        if isinstance(seg, DynamicSegment):
            return seg
    return None


def _read_dynamic_info(ef: ELFFile) -> _DynamicInfo:
    dyn = _get_dynamic_table(ef)
    if dyn is None:
        return _DynamicInfo(sonames=(), needed=(), rpaths=(), runpaths=(), has_static_tls=False)
    sonames: list[str] = []
    needed: list[str] = []
    rpaths: list[str] = []
    runpaths: list[str] = []
    has_static_tls = False
    for tag in dyn.iter_tags():
        d_tag = tag.entry.d_tag
        if d_tag == "DT_SONAME":
            sonames.append(str(getattr(tag, "soname", "")))
        elif d_tag == "DT_NEEDED":
            needed.append(str(getattr(tag, "needed", "")))
        elif d_tag == "DT_RPATH":
            rpaths.append(str(getattr(tag, "rpath", "")))
        elif d_tag == "DT_RUNPATH":
            runpaths.append(str(getattr(tag, "runpath", "")))
        elif d_tag == "DT_FLAGS" and (int(tag.entry.d_val) & _DF_STATIC_TLS) != 0:
            has_static_tls = True
    return _DynamicInfo(
        sonames=tuple(sonames),
        needed=tuple(needed),
        rpaths=tuple(rpaths),
        runpaths=tuple(runpaths),
        has_static_tls=has_static_tls,
    )


def _get_dynsym(ef: ELFFile) -> SymbolTableSection | None:
    for sec in ef.iter_sections():
        if isinstance(sec, SymbolTableSection) and sec["sh_type"] == "SHT_DYNSYM":
            return sec
    return None


def _build_version_tables(
    ef: ELFFile,
) -> tuple[GNUVerSymSection | None, dict[int, str], dict[int, str]]:
    versym: GNUVerSymSection | None = None
    verdef_map: dict[int, str] = {}
    verneed_map: dict[int, str] = {}
    for sec in ef.iter_sections():
        if isinstance(sec, GNUVerSymSection):
            versym = sec
        elif isinstance(sec, GNUVerDefSection):
            for verdef, verdaux_iter in sec.iter_versions():
                first = next(verdaux_iter, None)
                if first is not None:
                    verdef_map[int(verdef["vd_ndx"]) & 0x7FFF] = str(first.name)
        elif isinstance(sec, GNUVerNeedSection):
            for _verneed, vernaux_iter in sec.iter_versions():
                for vernaux in vernaux_iter:
                    verneed_map[int(vernaux["vna_other"]) & 0x7FFF] = str(vernaux.name)
    return versym, verdef_map, verneed_map


def _collect_defined_symbols_elf(ef: ELFFile) -> set[str]:
    dynsym = _get_dynsym(ef)
    if dynsym is None:
        return set()
    versym, verdef_map, _ = _build_version_tables(ef)
    syms: set[str] = set()
    for idx, sym in enumerate(dynsym.iter_symbols()):
        if not sym.name or sym["st_shndx"] == "SHN_UNDEF":
            continue
        ver_name: str | None = None
        hidden = False
        if versym is not None:
            raw_ndx = versym.get_symbol(idx)["ndx"]
            if isinstance(raw_ndx, int):
                hidden = bool(raw_ndx & 0x8000)
                ver_name = verdef_map.get(raw_ndx & 0x7FFF)
        if ver_name:
            if hidden:
                syms.add(f"{sym.name}@{ver_name}")
            else:
                syms.add(sym.name)
                syms.add(f"{sym.name}@{ver_name}")
                syms.add(f"{sym.name}@@{ver_name}")
        else:
            syms.add(sym.name)
    return syms


def collect_defined_symbols(elf_path: str) -> set[str]:
    with open(elf_path, "rb") as fh:
        return _collect_defined_symbols_elf(ELFFile(fh))


def _collect_undefined_symbols_elf(ef: ELFFile, *, allow_weak: bool) -> list[str]:
    dynsym = _get_dynsym(ef)
    if dynsym is None:
        return []
    versym, _, verneed_map = _build_version_tables(ef)
    undefs: list[str] = []
    for idx, sym in enumerate(dynsym.iter_symbols()):
        if not sym.name or sym["st_shndx"] != "SHN_UNDEF":
            continue
        if allow_weak and sym["st_info"]["bind"] == "STB_WEAK":
            continue
        ver_name: str | None = None
        if versym is not None:
            raw_ndx = versym.get_symbol(idx)["ndx"]
            if isinstance(raw_ndx, int):
                ver_name = verneed_map.get(raw_ndx & 0x7FFF)
        undefs.append(f"{sym.name}@{ver_name}" if ver_name else sym.name)
    return undefs


def read_exported_symbols(elf_path: str) -> set[str]:
    with open(elf_path, "rb") as fh:
        ef = ELFFile(fh)
        dynsym = _get_dynsym(ef)
        if dynsym is None:
            return set()
        syms: set[str] = set()
        for sym in dynsym.iter_symbols():
            if (
                sym.name
                and sym["st_shndx"] != "SHN_UNDEF"
                and sym["st_info"]["bind"] in ("STB_GLOBAL", "STB_WEAK")
                and sym["st_other"]["visibility"] == "STV_DEFAULT"
            ):
                syms.add(sym.name)
        return syms


def read_dynamic_symbols_display(elf_path: str) -> set[str]:
    """Returns all dynamic symbol names formatted like readelf --dyn-syms (with @/@@ version)."""
    with open(elf_path, "rb") as fh:
        ef = ELFFile(fh)
        dynsym = _get_dynsym(ef)
        if dynsym is None:
            return set()
        versym, verdef_map, verneed_map = _build_version_tables(ef)
        syms: set[str] = set()
        for idx, sym in enumerate(dynsym.iter_symbols()):
            if not sym.name:
                continue
            if versym is not None:
                raw_ndx = versym.get_symbol(idx)["ndx"]
                if isinstance(raw_ndx, int):
                    ver_idx = raw_ndx & 0x7FFF
                    if sym["st_shndx"] == "SHN_UNDEF":
                        ver_name = verneed_map.get(ver_idx)
                        if ver_name:
                            syms.add(f"{sym.name}@{ver_name}")
                            continue
                    else:
                        ver_name = verdef_map.get(ver_idx)
                        if ver_name:
                            sep = "@" if (raw_ndx & 0x8000) else "@@"
                            syms.add(f"{sym.name}{sep}{ver_name}")
                            continue
            syms.add(sym.name)
        return syms


def read_jump_slot_relocations(elf_path: str) -> set[str]:
    """Returns symbol names referenced by R_AARCH64_JUMP_SLOT PLT relocations."""
    with open(elf_path, "rb") as fh:
        ef = ELFFile(fh)
        syms: set[str] = set()
        for sec in ef.iter_sections():
            if not isinstance(sec, RelocationSection):
                continue
            symtab = ef.get_section(int(sec["sh_link"]))
            if not isinstance(symtab, SymbolTableSection):
                continue
            for rel in sec.iter_relocations():
                if int(rel["r_info_type"]) == _R_AARCH64_JUMP_SLOT:
                    sym = symtab.get_symbol(int(rel["r_info_sym"]))
                    if sym.name:
                        syms.add(sym.name)
        return syms


def has_gnu_build_id(elf_path: str) -> bool:
    """Returns True if the ELF contains a GNU NT_GNU_BUILD_ID note."""
    with open(elf_path, "rb") as fh:
        ef = ELFFile(fh)
        for seg in ef.iter_segments():
            if isinstance(seg, NoteSegment):
                for note in seg.iter_notes():
                    if note["n_name"] == "GNU" and note["n_type"] == "NT_GNU_BUILD_ID":
                        return True
        for sec in ef.iter_sections():
            if isinstance(sec, NoteSection):
                for note in sec.iter_notes():
                    if note["n_name"] == "GNU" and note["n_type"] == "NT_GNU_BUILD_ID":
                        return True
        return False


def _verify_no_static_tls(ef: ELFFile, elf: str, dyn: _DynamicInfo) -> None:
    # Android API 29+ uses native ELF TLS; Bionic's dlopen rejects initial-exec TLS
    # (DF_STATIC_TLS / R_AARCH64_TLS_TPREL64) in APK shared libraries.
    if dyn.has_static_tls:
        raise RuntimeError(
            f"{elf} sets DF_STATIC_TLS (initial-exec TLS), which Android Bionic dlopen rejects"
        )
    for sec in ef.iter_sections():
        if not isinstance(sec, RelocationSection):
            continue
        for rel in sec.iter_relocations():
            if int(rel["r_info_type"]) == _R_AARCH64_TLS_TPREL64:
                raise RuntimeError(
                    f"{elf} contains R_AARCH64_TLS_TPREL64 (initial-exec TLS), "
                    "incompatible with Android dlopen"
                )


def _verify_required_rodata_strings(ef: ELFFile, elf: str, required: list[str]) -> None:
    if not required:
        return
    rodata = ef.get_section_by_name(".rodata")
    if rodata is None:
        raise RuntimeError(
            f"{elf} missing .rodata section for required strings: {', '.join(required)}"
        )
    data = rodata.data()
    missing = [s for s in required if s.encode("utf-8") not in data]
    if missing:
        raise RuntimeError(f"{elf} missing required .rodata strings: {', '.join(missing)}")


def audit_android_api(spec: Mapping[str, Any]) -> None:
    elf = str(spec["elf"])
    stubs_dir = str(spec["stubs_dir"])
    extra_providers: Mapping[str, str] = spec.get("extra_providers", {})
    api_level = int(spec["api_level"])

    verify_16kb_alignment(elf)

    with open(elf, "rb") as fh:
        ef = ELFFile(fh)
        dyn = _read_dynamic_info(ef)
        _verify_no_static_tls(ef, elf, dyn)

        expected_soname = str(spec.get("expected_soname", ""))
        if expected_soname and list(dyn.sonames) != [expected_soname]:
            raise RuntimeError(
                f"{elf} DT_SONAME is {list(dyn.sonames)!r}, expected [{expected_soname!r}]"
            )

        needed = list(dyn.needed)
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
                    f"{elf} needs {lib}, absent from Android API {api_level} stubs "
                    f"({stubs_dir}) and extra providers"
                )
            for provider in providers:
                available |= collect_defined_symbols(provider)

        allow_weak = bool(spec.get("allow_weak_undefined", True))
        for sym in _collect_undefined_symbols_elf(ef, allow_weak=allow_weak):
            if sym not in available:
                raise RuntimeError(
                    f"{elf} imports {sym}, absent from Android API {api_level} stubs "
                    f"and providers ({needed})"
                )

        required_exports = [str(s) for s in spec.get("required_exports", [])]
        if required_exports:
            defined = _collect_defined_symbols_elf(ef)
            missing = [s for s in required_exports if s not in defined]
            if missing:
                raise RuntimeError(f"{elf} missing required exports: {', '.join(missing)}")

        _verify_required_rodata_strings(
            ef,
            elf,
            [str(s) for s in spec.get("required_rodata_strings", [])],
        )


def audit_guest_elf(spec: Mapping[str, Any]) -> None:
    elf = str(spec["elf"])
    expected_machine = str(spec.get("expected_machine", "AArch64"))
    expected_e_machine = _MACHINE_ALIASES.get(expected_machine)
    if expected_e_machine is None:
        raise RuntimeError(f"{elf}: unsupported expected_machine {expected_machine!r}")

    with open(elf, "rb") as fh:
        try:
            ef = ELFFile(fh)
        except ELFError as exc:
            raise RuntimeError(f"{elf} is not an {expected_machine} ELF64 binary") from exc

        if ef.elfclass != 64 or ef.header["e_machine"] != expected_e_machine:
            raise RuntimeError(f"{elf} is not an {expected_machine} ELF64 binary")

        expected_interp = str(spec.get("expected_interp", ""))
        if expected_interp:
            interp_seg = next(
                (seg for seg in ef.iter_segments() if isinstance(seg, InterpSegment)),
                None,
            )
            if interp_seg is None:
                raise RuntimeError(f"{elf} missing PT_INTERP program header")
            actual_interp = str(interp_seg.get_interp_name()).strip()
            if actual_interp != expected_interp:
                raise RuntimeError(
                    f"{elf} PT_INTERP is {actual_interp!r}, expected {expected_interp!r}"
                )

        dyn = _read_dynamic_info(ef)
        expected_soname = str(spec.get("expected_soname", ""))
        if expected_soname and list(dyn.sonames) != [expected_soname]:
            raise RuntimeError(
                f"{elf} DT_SONAME is {list(dyn.sonames)!r}, expected [{expected_soname!r}]"
            )
        if bool(spec.get("forbid_runpath", True)) and dyn.runpaths:
            raise RuntimeError(
                f"{elf} unexpectedly uses DT_RUNPATH ({list(dyn.runpaths)!r}) instead of DT_RPATH"
            )
        if bool(spec.get("forbid_static_tls", False)) and dyn.has_static_tls:
            raise RuntimeError(f"{elf} sets DF_STATIC_TLS, which breaks dlopen() under glibc")

        rpaths = list(dyn.rpaths)
        expected_rpath = str(spec.get("expected_rpath", ""))
        if expected_rpath and rpaths != [expected_rpath]:
            raise RuntimeError(f"{elf} DT_RPATH is {rpaths!r}, expected [{expected_rpath!r}]")
        expected_rpath_pattern = str(spec.get("expected_rpath_pattern", ""))
        if expected_rpath_pattern and not any(
            re.fullmatch(expected_rpath_pattern, r) for r in rpaths
        ):
            raise RuntimeError(
                f"{elf} missing expected DT_RPATH matching [{expected_rpath_pattern}]: {rpaths!r}"
            )

        forbidden_prefixes = [str(p) for p in spec.get("forbidden_needed_prefixes", [])]
        if forbidden_prefixes:
            for lib in dyn.needed:
                if any(lib.startswith(pfx) for pfx in forbidden_prefixes):
                    raise RuntimeError(f"{elf} has forbidden DT_NEEDED library: {lib}")

        max_glibc_minor = int(spec.get("max_glibc_minor", 0))
        if max_glibc_minor:
            for sec in ef.iter_sections():
                if isinstance(sec, GNUVerNeedSection):
                    for _verneed, vernaux_iter in sec.iter_versions():
                        for vernaux in vernaux_iter:
                            ver_name = str(vernaux.name)
                            match = _GLIBC_VER_RE.match(ver_name)
                            if match:
                                minor = int(match.group(1))
                                if minor > max_glibc_minor:
                                    raise RuntimeError(
                                        f"{elf} requires unsupported glibc symbol version "
                                        f"{ver_name} (> GLIBC_2.{max_glibc_minor})"
                                    )
                elif isinstance(sec, GNUVerDefSection):
                    for _verdef, verdaux_iter in sec.iter_versions():
                        for verdaux in verdaux_iter:
                            ver_name = str(verdaux.name)
                            match = _GLIBC_VER_RE.match(ver_name)
                            if match:
                                minor = int(match.group(1))
                                if minor > max_glibc_minor:
                                    raise RuntimeError(
                                        f"{elf} defines unsupported glibc symbol version "
                                        f"{ver_name} (> GLIBC_2.{max_glibc_minor})"
                                    )


def main() -> None:
    if len(sys.argv) != 4:
        raise RuntimeError("usage: elf_audit.py <android|guest> <spec.json> <stamp>")
    mode, spec_path, stamp_path = sys.argv[1:4]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)
    if mode == "android":
        audit_android_api(spec)
    elif mode == "guest":
        audit_guest_elf(spec)
    else:
        raise RuntimeError(f"unknown elf_audit mode: {mode!r}")

    with open(stamp_path, "w", encoding="utf-8") as f:
        f.write("OK\n")


if __name__ == "__main__":
    main()
