"""Unit tests for pyelftools-backed ELF64/Android/Guest/EROFS auditing."""

from __future__ import annotations

import io
import struct
import tempfile
import unittest
from pathlib import Path

from bazel.rules import elf_audit

_ET_DYN = 3
_EM_AARCH64 = 183
_EM_X86_64 = 62
_PT_LOAD = 1
_PT_INTERP = 3
_PT_NOTE = 4
_PF_R = 4
_PF_W = 2

_SHT_NULL = 0
_SHT_PROGBITS = 1
_SHT_STRTAB = 3
_SHT_RELA = 4
_SHT_DYNAMIC = 6
_SHT_NOTE = 7
_SHT_DYNSYM = 11
_SHT_GNU_VERSYM = 0x6FFFFFFF
_SHT_GNU_VERDEF = 0x6FFFFFFD
_SHT_GNU_VERNEED = 0x6FFFFFFE

_DT_NULL = 0
_DT_NEEDED = 1
_DT_STRTAB = 5
_DT_SONAME = 14
_DT_RPATH = 15
_DT_RUNPATH = 29
_DT_FLAGS = 30
_DF_STATIC_TLS = 0x10

_STB_GLOBAL = 1
_STB_WEAK = 2
_STT_FUNC = 2
_STV_DEFAULT = 0
_STV_HIDDEN = 2

_R_AARCH64_JUMP_SLOT = 1026
_R_AARCH64_TLS_TPREL64 = 1030


def _align4(n: int) -> int:
    return (n + 3) & ~3


def _elf64_ehdr(
    *,
    e_type: int = _ET_DYN,
    e_machine: int = _EM_AARCH64,
    e_phoff: int = 64,
    e_shoff: int = 0,
    e_phentsize: int = 56,
    e_phnum: int = 0,
    e_shentsize: int = 64,
    e_shnum: int = 0,
    e_shstrndx: int = 0,
) -> bytes:
    e_ident = b"\x7fELF\x02\x01\x01" + b"\x00" * 9
    return e_ident + struct.pack(
        "<HHIQQQIHHHHHH",
        e_type,
        e_machine,
        1,
        0,
        e_phoff,
        e_shoff,
        0,
        64,
        e_phentsize,
        e_phnum,
        e_shentsize,
        e_shnum,
        e_shstrndx,
    )


def _elf64_phdr(
    p_type: int,
    p_flags: int,
    p_offset: int,
    p_vaddr: int,
    p_filesz: int,
    p_memsz: int,
    p_align: int,
) -> bytes:
    return struct.pack(
        "<IIQQQQQQ",
        p_type,
        p_flags,
        p_offset,
        p_vaddr,
        p_vaddr,
        p_filesz,
        p_memsz,
        p_align,
    )


def _elf64_shdr(
    sh_name: int,
    sh_type: int,
    sh_flags: int,
    sh_addr: int,
    sh_offset: int,
    sh_size: int,
    sh_link: int = 0,
    sh_info: int = 0,
    sh_addralign: int = 8,
    sh_entsize: int = 0,
) -> bytes:
    return struct.pack(
        "<IIQQQQIIQQ",
        sh_name,
        sh_type,
        sh_flags,
        sh_addr,
        sh_offset,
        sh_size,
        sh_link,
        sh_info,
        sh_addralign,
        sh_entsize,
    )


def _make_note(name: bytes, n_type: int, desc: bytes) -> bytes:
    name_nul = name if name.endswith(b"\x00") else name + b"\x00"
    name_pad = b"\x00" * (_align4(len(name_nul)) - len(name_nul))
    desc_pad = b"\x00" * (_align4(len(desc)) - len(desc))
    return (
        struct.pack("<III", len(name_nul), len(desc), n_type)
        + name_nul
        + name_pad
        + desc
        + desc_pad
    )


class _StrTab:
    def __init__(self) -> None:
        self._buf = bytearray(b"\x00")
        self._offsets: dict[str, int] = {"": 0}

    def add(self, s: str) -> int:
        if s in self._offsets:
            return self._offsets[s]
        off = len(self._buf)
        self._buf.extend(s.encode("utf-8") + b"\x00")
        self._offsets[s] = off
        return off

    def raw(self) -> bytes:
        return bytes(self._buf)


def _build_synthetic_elf(
    *,
    e_machine: int = _EM_AARCH64,
    p_align: int = elf_audit.ELF_PAGE_SIZE,
    p_offset: int = 0,
    p_vaddr: int = 0,
    interp: str = "",
    soname: str = "",
    needed: list[str] | None = None,
    rpath: str = "",
    runpath: str = "",
    static_tls_flag: bool = False,
    symbols: list[tuple[str, int, int, int, int]] | None = None,
    verdefs: list[tuple[int, str]] | None = None,
    verneeds: list[tuple[str, list[tuple[int, str]]]] | None = None,
    relocs: list[tuple[int, int]] | None = None,
    gnu_build_id: bytes | None = None,
    rodata: bytes | None = None,
) -> bytes:
    """Builds a minimal valid ELF64 file with dynamic, symbol, version, relocation, and note tables.

    Each symbol tuple is (name, bind, vis, shndx, versym_ndx).
    Each reloc tuple is (sym_index, reloc_type).
    """
    shstr = _StrTab()
    dynstr = _StrTab()

    phdr_specs: list[tuple[int, int, int, int, int, int, int]] = []
    # Reserve space for up to 3 phdrs right after 64-byte ehdr.
    num_phdrs = 1 + (1 if interp else 0) + (1 if gnu_build_id is not None else 0)
    cursor = 64 + num_phdrs * 56

    interp_off = 0
    interp_bytes = b""
    if interp:
        interp_bytes = interp.encode("utf-8") + b"\x00"
        interp_off = cursor
        cursor += len(interp_bytes)

    note_off = 0
    note_bytes = b""
    if gnu_build_id is not None:
        cursor = (cursor + 7) & ~7
        note_bytes = _make_note(b"GNU", 3, gnu_build_id)
        note_off = cursor
        cursor += len(note_bytes)

    # Pre-register strings in dynstr.
    soname_off = dynstr.add(soname) if soname else 0
    needed_offs = [dynstr.add(lib) for lib in (needed or [])]
    rpath_off = dynstr.add(rpath) if rpath else 0
    runpath_off = dynstr.add(runpath) if runpath else 0

    sym_entries: list[bytes] = [struct.pack("<IBBHQQ", 0, 0, 0, 0, 0, 0)]
    versym_entries: list[int] = [0]
    for sym_name, bind, vis, shndx, ver_ndx in symbols or []:
        name_off = dynstr.add(sym_name)
        st_info = (bind << 4) | _STT_FUNC
        sym_entries.append(struct.pack("<IBBHQQ", name_off, st_info, vis, shndx, 0, 0))
        versym_entries.append(ver_ndx)

    verdef_bytes = bytearray()
    if verdefs:
        for i, (vd_ndx, vd_name) in enumerate(verdefs):
            name_off = dynstr.add(vd_name)
            vd_next = 28 if i + 1 < len(verdefs) else 0
            verdef_bytes.extend(struct.pack("<HHHHIII", 1, 0, vd_ndx, 1, 0, 20, vd_next))
            verdef_bytes.extend(struct.pack("<II", name_off, 0))

    verneed_bytes = bytearray()
    if verneeds:
        for i, (lib_name, aux_list) in enumerate(verneeds):
            file_off = dynstr.add(lib_name)
            entry_size = 16 + 16 * len(aux_list)
            vn_next = entry_size if i + 1 < len(verneeds) else 0
            verneed_bytes.extend(struct.pack("<HHIII", 1, len(aux_list), file_off, 16, vn_next))
            for j, (vna_other, vna_name) in enumerate(aux_list):
                vna_name_off = dynstr.add(vna_name)
                vna_next = 16 if j + 1 < len(aux_list) else 0
                verneed_bytes.extend(struct.pack("<IHHII", 0, 0, vna_other, vna_name_off, vna_next))

    dynstr_bytes = dynstr.raw()

    # Lay out sections after notes/interp.
    sections_data: list[tuple[str, int, bytes, int, int, int]] = []
    # (sec_name, sh_type, data, link_idx, info, entsize)
    # Section indices:
    # 0: NULL
    # 1: .shstrtab
    # 2: .dynstr
    # 3: .dynamic
    # 4: .dynsym
    # optional: .gnu.version, .gnu.version_d, .gnu.version_r, .rela.dyn, .note.gnu.build-id

    cursor = (cursor + 7) & ~7
    dynstr_off = cursor
    cursor += len(dynstr_bytes)

    dyn_entries: list[tuple[int, int]] = [(_DT_STRTAB, dynstr_off)]
    if soname:
        dyn_entries.append((_DT_SONAME, soname_off))
    dyn_entries.extend((_DT_NEEDED, off) for off in needed_offs)
    if rpath:
        dyn_entries.append((_DT_RPATH, rpath_off))
    if runpath:
        dyn_entries.append((_DT_RUNPATH, runpath_off))
    if static_tls_flag:
        dyn_entries.append((_DT_FLAGS, _DF_STATIC_TLS))
    dyn_entries.append((_DT_NULL, 0))
    dynamic_bytes = b"".join(struct.pack("<QQ", tag, val) for tag, val in dyn_entries)

    dynsym_bytes = b"".join(sym_entries)
    versym_bytes = b"".join(struct.pack("<H", v) for v in versym_entries)
    rela_bytes = b"".join(
        struct.pack("<QQq", 0, (sym_idx << 32) | rel_type, 0)
        for sym_idx, rel_type in (relocs or [])
    )

    # Assemble payload blob and record section offsets.
    body = bytearray(b"\x00" * (64 + num_phdrs * 56))
    if interp:
        body.extend(interp_bytes)
    if gnu_build_id is not None:
        while len(body) % 8:
            body.append(0)
        assert len(body) == note_off
        body.extend(note_bytes)
    while len(body) % 8:
        body.append(0)
    assert len(body) == dynstr_off
    body.extend(dynstr_bytes)

    def _append_sec(
        sec_name: str,
        sh_type: int,
        data: bytes,
        *,
        sh_link: int = 0,
        sh_info: int = 0,
        sh_entsize: int = 0,
    ) -> tuple[int, int, int, int, int, int, int]:
        while len(body) % 8:
            body.append(0)
        off = len(body)
        body.extend(data)
        return (shstr.add(sec_name), sh_type, off, len(data), sh_link, sh_info, sh_entsize)

    sec_records: list[tuple[int, int, int, int, int, int, int]] = []
    # Index 1 placeholder (.shstrtab filled last), index 2 = .dynstr (already written)
    dynstr_name_off = shstr.add(".dynstr")
    sec_records.append((dynstr_name_off, _SHT_STRTAB, dynstr_off, len(dynstr_bytes), 0, 0, 0))
    # Index 3 = .dynamic (link -> 2 .dynstr)
    sec_records.append(
        _append_sec(".dynamic", _SHT_DYNAMIC, dynamic_bytes, sh_link=2, sh_entsize=16)
    )
    # Index 4 = .dynsym (link -> 2 .dynstr)
    sec_records.append(_append_sec(".dynsym", _SHT_DYNSYM, dynsym_bytes, sh_link=2, sh_entsize=24))
    if verdefs or verneeds:
        sec_records.append(
            _append_sec(".gnu.version", _SHT_GNU_VERSYM, versym_bytes, sh_link=4, sh_entsize=2)
        )
    if verdefs:
        sec_records.append(
            _append_sec(
                ".gnu.version_d",
                _SHT_GNU_VERDEF,
                bytes(verdef_bytes),
                sh_link=2,
                sh_info=len(verdefs),
            )
        )
    if verneeds:
        sec_records.append(
            _append_sec(
                ".gnu.version_r",
                _SHT_GNU_VERNEED,
                bytes(verneed_bytes),
                sh_link=2,
                sh_info=len(verneeds),
            )
        )
    if rela_bytes:
        sec_records.append(
            _append_sec(".rela.dyn", _SHT_RELA, rela_bytes, sh_link=4, sh_entsize=24)
        )
    if gnu_build_id is not None:
        sec_records.append(
            (shstr.add(".note.gnu.build-id"), _SHT_NOTE, note_off, len(note_bytes), 0, 0, 0)
        )
    if rodata is not None:
        sec_records.append(_append_sec(".rodata", _SHT_PROGBITS, rodata))

    shstr_name_off = shstr.add(".shstrtab")
    shstr_bytes = shstr.raw()
    while len(body) % 8:
        body.append(0)
    shstr_off = len(body)
    body.extend(shstr_bytes)

    while len(body) % 8:
        body.append(0)
    shoff = len(body)

    shdrs = bytearray()
    # Index 0: NULL
    shdrs.extend(_elf64_shdr(0, _SHT_NULL, 0, 0, 0, 0))
    # Index 1: .shstrtab
    shdrs.extend(_elf64_shdr(shstr_name_off, _SHT_STRTAB, 0, 0, shstr_off, len(shstr_bytes)))
    for s_name, s_type, s_off, s_size, s_link, s_info, s_entsize in sec_records:
        shdrs.extend(
            _elf64_shdr(
                s_name,
                s_type,
                0,
                s_off,
                s_off,
                s_size,
                sh_link=s_link,
                sh_info=s_info,
                sh_entsize=s_entsize,
            )
        )

    body.extend(shdrs)
    total_size = len(body)

    phdr_specs.append((_PT_LOAD, _PF_R, p_offset, p_vaddr, total_size, total_size, p_align))
    if interp:
        phdr_specs.append(
            (_PT_INTERP, _PF_R, interp_off, interp_off, len(interp_bytes), len(interp_bytes), 1)
        )
    if gnu_build_id is not None:
        phdr_specs.append(
            (_PT_NOTE, _PF_R, note_off, note_off, len(note_bytes), len(note_bytes), 4)
        )

    ehdr = _elf64_ehdr(
        e_machine=e_machine,
        e_phoff=64,
        e_shoff=shoff,
        e_phnum=len(phdr_specs),
        e_shnum=2 + len(sec_records),
        e_shstrndx=1,
    )
    phdrs = b"".join(_elf64_phdr(*spec) for spec in phdr_specs)
    body[: len(ehdr)] = ehdr
    body[64 : 64 + len(phdrs)] = phdrs
    del sections_data
    return bytes(body)


def _build_erofs_elf_bytes(
    *,
    e_type: int = _ET_DYN,
    e_machine: int = _EM_AARCH64,
    p_flags: int = _PF_R,
    p_align: int = elf_audit.ELF_PAGE_SIZE,
    note_name: bytes = b"ASL_EROFS",
    note_type: int = 0x41534C01,
    note_version: int = 1,
    block_size: int = elf_audit.ELF_PAGE_SIZE,
    payload_size: int = 4096,
    duplicate_note: bool = False,
    truncate_note: bool = False,
    erofs_magic: int = 0xE0F5E1E2,
    erofs_blkszbits: int = 14,
) -> bytes:
    total_size = elf_audit.ELF_PAGE_SIZE + payload_size
    desc = struct.pack("<IIQQ", note_version, block_size, elf_audit.ELF_PAGE_SIZE, payload_size)
    note_blob = _make_note(note_name, note_type, desc)
    if duplicate_note:
        note_blob = note_blob + note_blob
    if truncate_note:
        note_blob = note_blob[:-4]

    note_off = 64 + 2 * 56
    ehdr = _elf64_ehdr(e_type=e_type, e_machine=e_machine, e_phoff=64, e_phnum=2)
    ph_load = _elf64_phdr(_PT_LOAD, p_flags, 0, 0, total_size, total_size, p_align)
    ph_note = _elf64_phdr(_PT_NOTE, _PF_R, note_off, note_off, len(note_blob), len(note_blob), 4)

    header_page = bytearray(elf_audit.ELF_PAGE_SIZE)
    header_page[:64] = ehdr
    header_page[64 : 64 + 56] = ph_load
    header_page[64 + 56 : 64 + 112] = ph_note
    header_page[note_off : note_off + len(note_blob)] = note_blob

    erofs_payload = bytearray(payload_size)
    struct.pack_into("<I", erofs_payload, elf_audit.EROFS_SUPERBLOCK_OFFSET, erofs_magic)
    erofs_payload[elf_audit.EROFS_SUPERBLOCK_OFFSET + 12] = erofs_blkszbits
    return bytes(header_page) + bytes(erofs_payload)


class ElfAuditTest(unittest.TestCase):
    def test_verify_16kb_alignment_stream(self) -> None:
        valid = _build_synthetic_elf(p_align=0x4000, p_offset=0, p_vaddr=0)
        elf_audit.verify_16kb_alignment_stream("valid.so", io.BytesIO(valid))

        bad_align = _build_synthetic_elf(p_align=0x1000)
        with self.assertRaisesRegex(ValueError, "16 KB aligned"):
            elf_audit.verify_16kb_alignment_stream("bad_align.so", io.BytesIO(bad_align))

        bad_cong = _build_synthetic_elf(p_align=0x4000, p_offset=0, p_vaddr=0x1000)
        with self.assertRaisesRegex(ValueError, "congruence"):
            elf_audit.verify_16kb_alignment_stream("bad_cong.so", io.BytesIO(bad_cong))

        with self.assertRaisesRegex(ValueError, "Not an ELF64"):
            elf_audit.verify_16kb_alignment_stream("not_elf.so", io.BytesIO(b"not an elf"))

        # Forward-only stream skip when e_phoff > 64.
        phdr = _elf64_phdr(_PT_LOAD, _PF_R, 0, 0, 0x4000, 0x4000, 0x4000)
        shifted = _elf64_ehdr(e_phoff=128, e_phnum=1) + b"\x00" * 64 + phdr
        elf_audit.verify_16kb_alignment_stream("shifted.so", io.BytesIO(shifted))

    def test_parse_erofs_elf_header_stream(self) -> None:
        blob = _build_erofs_elf_bytes()
        offset, size = elf_audit.parse_erofs_elf_header_stream(
            "libasl.erofs.test.so",
            io.BytesIO(blob),
            len(blob),
            note_name=b"ASL_EROFS\x00",
            note_type=0x41534C01,
        )
        self.assertEqual((offset, size), (0x4000, 4096))

        for label, bad_blob, pattern in [
            ("writable_load", _build_erofs_elf_bytes(p_flags=_PF_R | _PF_W), "PF_R"),
            ("wrong_machine", _build_erofs_elf_bytes(e_machine=_EM_X86_64), "ET_DYN/EM_AARCH64"),
            ("dup_note", _build_erofs_elf_bytes(duplicate_note=True), "duplicate"),
            ("trunc_note", _build_erofs_elf_bytes(truncate_note=True), "truncated PT_NOTE"),
            ("wrong_ver", _build_erofs_elf_bytes(note_version=2), "unsupported ASL_EROFS version"),
            ("bad_magic", _build_erofs_elf_bytes(erofs_magic=0xDEADBEEF), "invalid EROFS magic"),
            ("bad_blksz", _build_erofs_elf_bytes(erofs_blkszbits=12), "blkszbits=12"),
        ]:
            with (
                self.subTest(case=label),
                self.assertRaisesRegex(ValueError, pattern),
            ):
                elf_audit.parse_erofs_elf_header_stream(
                    label,
                    io.BytesIO(bad_blob),
                    len(bad_blob),
                    note_name=b"ASL_EROFS\x00",
                    note_type=0x41534C01,
                )

    def test_audit_android_api_symbols_versions_and_tls(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stubs_dir = root / "stubs"
            stubs_dir.mkdir()
            # Provider libc.so exports versioned default printf@@LIBC and hidden legacy_fn@LIBC_OLD.
            (stubs_dir / "libc.so").write_bytes(
                _build_synthetic_elf(
                    soname="libc.so",
                    symbols=[
                        ("printf", _STB_GLOBAL, _STV_DEFAULT, 1, 2),
                        ("legacy_fn", _STB_GLOBAL, _STV_DEFAULT, 1, 0x8003),
                    ],
                    verdefs=[(2, "LIBC"), (3, "LIBC_OLD")],
                )
            )

            good_so = root / "libdemo.so"
            good_so.write_bytes(
                _build_synthetic_elf(
                    soname="libdemo.so",
                    needed=["libc.so"],
                    symbols=[
                        ("printf", _STB_GLOBAL, _STV_DEFAULT, 0, 2),
                        ("legacy_fn", _STB_GLOBAL, _STV_DEFAULT, 0, 3),
                        ("optional_weak", _STB_WEAK, _STV_DEFAULT, 0, 0),
                        ("my_export", _STB_GLOBAL, _STV_DEFAULT, 1, 0),
                    ],
                    verneeds=[("libc.so", [(2, "LIBC"), (3, "LIBC_OLD")])],
                    rodata=b"\x0029.10.0-rc.2\x0037d3565\x00",
                )
            )
            elf_audit.audit_android_api(
                {
                    "elf": str(good_so),
                    "stubs_dir": str(stubs_dir),
                    "api_level": 29,
                    "expected_soname": "libdemo.so",
                    "required_exports": ["my_export"],
                    "required_rodata_strings": ["29.10.0-rc.2", "37d3565"],
                    "allow_weak_undefined": True,
                }
            )

            with self.assertRaisesRegex(RuntimeError, "missing-needle"):
                elf_audit.audit_android_api(
                    {
                        "elf": str(good_so),
                        "stubs_dir": str(stubs_dir),
                        "api_level": 29,
                        "required_rodata_strings": ["missing-needle"],
                    }
                )

            # Disallowing weak undefined must reject optional_weak.
            with self.assertRaisesRegex(RuntimeError, "optional_weak"):
                elf_audit.audit_android_api(
                    {
                        "elf": str(good_so),
                        "stubs_dir": str(stubs_dir),
                        "api_level": 29,
                        "allow_weak_undefined": False,
                    }
                )

            # Missing versioned symbol must be rejected.
            bad_ver = root / "libbadver.so"
            bad_ver.write_bytes(
                _build_synthetic_elf(
                    needed=["libc.so"],
                    symbols=[("thrd_sleep", _STB_GLOBAL, _STV_DEFAULT, 0, 2)],
                    verneeds=[("libc.so", [(2, "LIBC_R")])],
                )
            )
            with self.assertRaisesRegex(RuntimeError, "thrd_sleep@LIBC_R"):
                elf_audit.audit_android_api(
                    {"elf": str(bad_ver), "stubs_dir": str(stubs_dir), "api_level": 29}
                )

            # DF_STATIC_TLS and R_AARCH64_TLS_TPREL64 must both be rejected.
            tls_flag_so = root / "libtlsflag.so"
            tls_flag_so.write_bytes(_build_synthetic_elf(static_tls_flag=True))
            with self.assertRaisesRegex(RuntimeError, "DF_STATIC_TLS"):
                elf_audit.audit_android_api(
                    {"elf": str(tls_flag_so), "stubs_dir": str(stubs_dir), "api_level": 29}
                )

            tls_rel_so = root / "libtlsrel.so"
            tls_rel_so.write_bytes(
                _build_synthetic_elf(
                    symbols=[("tls_var", _STB_GLOBAL, _STV_DEFAULT, 1, 0)],
                    relocs=[(1, _R_AARCH64_TLS_TPREL64)],
                )
            )
            with self.assertRaisesRegex(RuntimeError, "R_AARCH64_TLS_TPREL64"):
                elf_audit.audit_android_api(
                    {"elf": str(tls_rel_so), "stubs_dir": str(stubs_dir), "api_level": 29}
                )

    def test_audit_guest_elf_and_graphics_helpers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            guest_bin = root / "guest_app"
            guest_bin.write_bytes(
                _build_synthetic_elf(
                    interp="/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1",
                    soname="libguest.so",
                    needed=["libc.so.6"],
                    rpath="$ORIGIN:$ORIGIN/private:$ORIGIN/..",
                    symbols=[
                        ("public_fn", _STB_GLOBAL, _STV_DEFAULT, 1, 0),
                        ("hidden_fn", _STB_GLOBAL, _STV_HIDDEN, 1, 0),
                        ("glDrawArrays", _STB_GLOBAL, _STV_DEFAULT, 0, 0),
                        ("call_once", _STB_GLOBAL, _STV_DEFAULT, 0, 2),
                    ],
                    verneeds=[("libc.so.6", [(2, "GLIBC_2.38")])],
                    relocs=[(3, _R_AARCH64_JUMP_SLOT)],
                    gnu_build_id=b"\xab\xcd\xef\x01",
                )
            )

            elf_audit.audit_guest_elf(
                {
                    "elf": str(guest_bin),
                    "expected_machine": "AArch64",
                    "expected_interp": "/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1",
                    "expected_soname": "libguest.so",
                    "expected_rpath_pattern": r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*",
                    "forbid_runpath": True,
                    "forbid_static_tls": True,
                    "forbidden_needed_prefixes": ["libc++.so"],
                    "max_glibc_minor": 38,
                }
            )
            self.assertEqual(elf_audit.read_exported_symbols(str(guest_bin)), {"public_fn"})
            self.assertEqual(elf_audit.read_jump_slot_relocations(str(guest_bin)), {"glDrawArrays"})
            self.assertTrue(elf_audit.has_gnu_build_id(str(guest_bin)))
            self.assertIn(
                "call_once@GLIBC_2.38", elf_audit.read_dynamic_symbols_display(str(guest_bin))
            )

            # GLIBC minor > max must fail (both 2-part and 3-part versions).
            with self.assertRaisesRegex(RuntimeError, r"GLIBC_2\.38"):
                elf_audit.audit_guest_elf({"elf": str(guest_bin), "max_glibc_minor": 37})

            glibc_3part = root / "libglibc3.so"
            glibc_3part.write_bytes(
                _build_synthetic_elf(
                    needed=["libc.so.6"],
                    symbols=[("fn_new", _STB_GLOBAL, _STV_DEFAULT, 0, 2)],
                    verneeds=[("libc.so.6", [(2, "GLIBC_2.39.1")])],
                )
            )
            elf_audit.audit_guest_elf({"elf": str(glibc_3part), "max_glibc_minor": 39})
            with self.assertRaisesRegex(RuntimeError, r"GLIBC_2\.39\.1"):
                elf_audit.audit_guest_elf({"elf": str(glibc_3part), "max_glibc_minor": 38})

            # RUNPATH must fail when forbid_runpath is True.
            runpath_so = root / "librunpath.so"
            runpath_so.write_bytes(_build_synthetic_elf(runpath="$ORIGIN"))
            with self.assertRaisesRegex(RuntimeError, "DT_RUNPATH"):
                elf_audit.audit_guest_elf({"elf": str(runpath_so), "forbid_runpath": True})

            # Wrong machine must fail.
            x64_so = root / "libx64.so"
            x64_so.write_bytes(_build_synthetic_elf(e_machine=_EM_X86_64))
            with self.assertRaisesRegex(RuntimeError, "AArch64 ELF64"):
                elf_audit.audit_guest_elf({"elf": str(x64_so), "expected_machine": "AArch64"})


if __name__ == "__main__":
    unittest.main()
