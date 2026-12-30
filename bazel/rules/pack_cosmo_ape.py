#!/usr/bin/env python3
"""Deterministically builds and splices Cosmopolitan Python Fat APE layers without recompression."""

from __future__ import annotations

import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
import zlib
from typing import NamedTuple

_ZIP_TIMESTAMP = (1980, 1, 1, 0, 0, 0)
_DOS_TIME = (_ZIP_TIMESTAMP[3] << 11) | (_ZIP_TIMESTAMP[4] << 5) | (_ZIP_TIMESTAMP[5] // 2)
_DOS_DATE = ((_ZIP_TIMESTAMP[0] - 1980) << 9) | (_ZIP_TIMESTAMP[1] << 5) | _ZIP_TIMESTAMP[2]
_LOCAL_SIG = b"PK\x03\x04"
_CD_SIG = b"PK\x01\x02"
_EOCD_SIG = b"PK\x05\x06"
_TOP_LEVEL_STRIP_PREFIXES = (
    "share/man/",
    "usr/share/terminfo/",
)


class _RawZipEntry(NamedTuple):
    name: str
    compress_type: int
    flag_bits: int
    crc: int
    compress_size: int
    file_size: int
    external_attr: int
    payload: bytes | None


def _detect_lib_prefix(names: list[str]) -> str:
    for name in names:
        m = re.match(r"^(lib/python\d+\.\d+/|Lib/)", name)
        if m:
            return m.group(1)
    raise RuntimeError("Could not detect Python stdlib prefix inside base cosmo-python archive")


def _should_strip(name: str, lib_prefix: str, strip_stdlib_prefixes: list[str]) -> bool:
    for top in _TOP_LEVEL_STRIP_PREFIXES:
        if name == top.rstrip("/") or name.startswith(top):
            return True
    if name.startswith(lib_prefix):
        rel = name[len(lib_prefix) :]
        for pref in strip_stdlib_prefixes:
            if rel == pref.rstrip("/") or rel.startswith(pref):
                return True
    return False


def _read_raw_zip(
    path: str,
    *,
    strip_stdlib_prefixes: list[str] | None = None,
    detect_lib_prefix: bool = True,
) -> tuple[bytes, str, dict[str, _RawZipEntry]]:
    with open(path, "rb") as bf:
        raw = bf.read()

    entries: dict[str, _RawZipEntry] = {}
    with zipfile.ZipFile(path, "r") as zf:
        infos = zf.infolist()
        if not infos:
            raise RuntimeError(f"{path}: empty ZIP archive")
        prefix_end = min(i.header_offset for i in infos)
        if raw[prefix_end : prefix_end + 4] != _LOCAL_SIG:
            raise RuntimeError(
                f"{path}: expected ZIP local header at offset {prefix_end}, "
                f"got {raw[prefix_end : prefix_end + 4]!r}"
            )
        lib_prefix = _detect_lib_prefix([i.filename for i in infos]) if detect_lib_prefix else ""
        for info in infos:
            name = info.filename
            if strip_stdlib_prefixes and _should_strip(name, lib_prefix, strip_stdlib_prefixes):
                continue
            if name.endswith("/"):
                entries[name] = _dir_entry(name)
                continue
            hdr_off = info.header_offset
            if raw[hdr_off : hdr_off + 4] != _LOCAL_SIG:
                raise RuntimeError(f"{path}: invalid local header for {name} at {hdr_off}")
            fname_len, extra_len = struct.unpack_from("<HH", raw, hdr_off + 26)
            data_start = hdr_off + 30 + fname_len + extra_len
            data_end = data_start + info.compress_size
            payload = raw[data_start:data_end]
            entries[name] = _RawZipEntry(
                name=name,
                compress_type=info.compress_type,
                flag_bits=info.flag_bits & ~0x0008,
                crc=info.CRC,
                compress_size=info.compress_size,
                file_size=info.file_size,
                external_attr=0o100644 << 16,
                payload=payload,
            )
    return raw[:prefix_end], lib_prefix, entries


def _deflate_entry(name: str, content: bytes) -> _RawZipEntry:
    comp = zlib.compressobj(level=9, method=zlib.DEFLATED, wbits=-zlib.MAX_WBITS)
    payload = comp.compress(content) + comp.flush()
    return _RawZipEntry(
        name=name,
        compress_type=zipfile.ZIP_DEFLATED,
        flag_bits=0,
        crc=zlib.crc32(content) & 0xFFFFFFFF,
        compress_size=len(payload),
        file_size=len(content),
        external_attr=0o100644 << 16,
        payload=payload,
    )


def _dir_entry(name: str) -> _RawZipEntry:
    return _RawZipEntry(
        name=name,
        compress_type=zipfile.ZIP_STORED,
        flag_bits=0,
        crc=0,
        compress_size=0,
        file_size=0,
        external_attr=(0o40755 << 16) | 0x10,
        payload=None,
    )


def _require_u32(value: int, field: str, output_path: str) -> None:
    if value < 0 or value > 0xFFFFFFFF:
        raise RuntimeError(f"{output_path}: ZIP64 unsupported ({field}={value})")


def _write_raw_zip(
    output_path: str,
    prefix: bytes,
    entries: dict[str, _RawZipEntry],
    *,
    executable: bool,
    verify_zip: bool = True,
) -> None:
    # Cosmopolitan zipos requires explicit directory entries for every directory prefix.
    parent_dirs: set[str] = set()
    for name in entries:
        parts = name.rstrip("/").split("/")
        for depth in range(1, len(parts)):
            parent_dirs.add("/".join(parts[:depth]) + "/")
    for d in parent_dirs:
        entries.setdefault(d, _dir_entry(d))

    if len(entries) > 0xFFFF:
        raise RuntimeError(f"{output_path}: ZIP64 unsupported (entries={len(entries)})")

    os.makedirs(os.path.dirname(os.path.abspath(output_path)), exist_ok=True)
    cd_records: list[bytes] = []
    with open(output_path, "wb") as out:
        out.write(prefix)
        for name in sorted(entries):
            entry = entries[name]
            name_bytes = name.encode("utf-8")
            flag_bits = entry.flag_bits | (0x0800 if not name.isascii() else 0)
            offset = out.tell()
            _require_u32(offset, f"local offset for {name}", output_path)
            _require_u32(entry.compress_size, f"compress_size for {name}", output_path)
            _require_u32(entry.file_size, f"file_size for {name}", output_path)
            payload = b"" if entry.payload is None else entry.payload
            local_hdr = struct.pack(
                "<4sHHHHHIIIHH",
                _LOCAL_SIG,
                20,
                flag_bits,
                entry.compress_type,
                _DOS_TIME,
                _DOS_DATE,
                entry.crc,
                entry.compress_size,
                entry.file_size,
                len(name_bytes),
                0,
            )
            out.write(local_hdr)
            out.write(name_bytes)
            out.write(payload)

            cd_records.append(
                struct.pack(
                    "<4sHHHHHHIIIHHHHHII",
                    _CD_SIG,
                    0x0314,
                    20,
                    flag_bits,
                    entry.compress_type,
                    _DOS_TIME,
                    _DOS_DATE,
                    entry.crc,
                    entry.compress_size,
                    entry.file_size,
                    len(name_bytes),
                    0,
                    0,
                    0,
                    0,
                    entry.external_attr,
                    offset,
                )
                + name_bytes
            )

        cd_offset = out.tell()
        cd_blob = b"".join(cd_records)
        _require_u32(cd_offset, "central directory offset", output_path)
        _require_u32(len(cd_blob), "central directory size", output_path)
        out.write(cd_blob)
        out.write(
            struct.pack(
                "<4sHHHHIIH",
                _EOCD_SIG,
                0,
                0,
                len(cd_records),
                len(cd_records),
                len(cd_blob),
                cd_offset,
                0,
            )
        )

    if executable:
        os.chmod(output_path, 0o755)

    if verify_zip:
        with zipfile.ZipFile(output_path, "r") as zchk:
            bad = zchk.testzip()
            if bad is not None:
                raise RuntimeError(f"{output_path}: corrupted ZIP entry {bad}")
            if executable and ".args" not in zchk.namelist():
                raise RuntimeError(f"{output_path}: missing .args entry")


def _copy_tree_filtered(
    src_root: str,
    dst_root: str,
    *,
    skip_pyi: bool = True,
    skip_dist_info: bool = True,
    ensure_init_py: bool = False,
) -> None:
    created_pkg_dirs: set[str] = set()
    for dirpath, dirnames, filenames in os.walk(src_root):
        dirnames[:] = sorted(
            d
            for d in dirnames
            if d != "__pycache__" and not (skip_dist_info and d.endswith(".dist-info"))
        )
        rel_dir = os.path.relpath(dirpath, src_root)
        for fname in sorted(filenames):
            if fname == ".root" or fname.endswith(".pyc"):
                continue
            if skip_pyi and fname.endswith(".pyi"):
                continue
            src_path = os.path.join(dirpath, fname)
            rel_path = fname if rel_dir == "." else os.path.join(rel_dir, fname)
            dst_path = os.path.join(dst_root, rel_path)
            os.makedirs(os.path.dirname(dst_path), exist_ok=True)
            shutil.copyfile(src_path, dst_path)
            if ensure_init_py and fname.endswith(".py") and rel_dir != ".":
                parts = rel_dir.split(os.sep)
                for idx in range(1, len(parts) + 1):
                    created_pkg_dirs.add(os.path.join(dst_root, *parts[:idx]))

    for pkg_dir in sorted(created_pkg_dirs):
        init_path = os.path.join(pkg_dir, "__init__.py")
        if not os.path.exists(init_path):
            with open(init_path, "wb") as f:
                f.write(b"")


def _extract_wheel_filtered(
    whl_path: str,
    dst_root: str,
    *,
    skip_pyi: bool = True,
    skip_dist_info: bool = True,
) -> None:
    with zipfile.ZipFile(whl_path, "r") as zf:
        for info in sorted(zf.infolist(), key=lambda i: i.filename):
            if info.is_dir():
                continue
            raw_name = info.filename.replace("\\", "/")
            if raw_name.startswith("/"):
                raise RuntimeError(f"{whl_path}: absolute path entry {info.filename!r}")
            parts = [p for p in raw_name.split("/") if p]
            if not parts or any(p in (".", "..") for p in parts):
                raise RuntimeError(f"{whl_path}: unsafe zip entry {info.filename!r}")
            if any(
                p == "__pycache__" or (skip_dist_info and p.endswith(".dist-info")) for p in parts
            ):
                continue
            fname = parts[-1]
            if fname == ".root" or fname.endswith(".pyc"):
                continue
            if skip_pyi and fname.endswith(".pyi"):
                continue
            dst_path = os.path.join(dst_root, *parts)
            os.makedirs(os.path.dirname(dst_path), exist_ok=True)
            with open(dst_path, "wb") as out:
                out.write(zf.read(info))


def _compile_stage(base_ape: str, stage_dir: str, site_packages_prefix: str, tmp_home: str) -> None:
    base_abs = os.path.abspath(base_ape)
    prefix_path = "/zip/" + site_packages_prefix.rstrip("/")
    compile_args = [
        "-I",
        "-m",
        "compileall",
        "-q",
        "-f",
        "-b",
        "--invalidation-mode=unchecked-hash",
        "-s",
        stage_dir,
        "-p",
        prefix_path,
        stage_dir,
    ]
    cmd = [base_abs, *compile_args] if os.name == "nt" else ["/bin/sh", base_abs, *compile_args]
    env = dict(os.environ)
    env["TMPDIR"] = tmp_home
    env["TEMP"] = tmp_home
    env["TMP"] = tmp_home
    env["HOME"] = tmp_home
    res = subprocess.run(cmd, check=False, env=env, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(
            f"cosmo-python compileall failed (exit {res.returncode}):\n{res.stdout}\n{res.stderr}"
        )


def _compile_spec_entries(
    base_path: str,
    site_packages_prefix: str,
    spec: dict[str, object],
    entries: dict[str, _RawZipEntry],
) -> None:
    wheels = spec.get("wheels", [])
    gen_dirs = spec.get("generated_dirs", [])
    srcs = spec.get("srcs", [])
    revision_file = str(spec.get("revision_file", ""))
    revision_module = str(spec.get("revision_module", ""))
    if not (wheels or gen_dirs or srcs or revision_module):
        return

    with tempfile.TemporaryDirectory(prefix="cosmo-pack-") as tmp_dir:
        stage_dir = os.path.join(tmp_dir, "stage")
        tmp_home = os.path.join(tmp_dir, "home")
        os.makedirs(stage_dir, exist_ok=True)
        os.makedirs(tmp_home, exist_ok=True)

        assert isinstance(wheels, list)
        for whl in wheels:
            _extract_wheel_filtered(str(whl), stage_dir, skip_pyi=True, skip_dist_info=True)

        assert isinstance(gen_dirs, list)
        for gen_dir in gen_dirs:
            _copy_tree_filtered(
                str(gen_dir),
                stage_dir,
                skip_pyi=True,
                skip_dist_info=True,
                ensure_init_py=True,
            )

        assert isinstance(srcs, list)
        for src_path, rel_path in srcs:
            dst_path = os.path.join(stage_dir, str(rel_path))
            os.makedirs(os.path.dirname(dst_path), exist_ok=True)
            shutil.copyfile(str(src_path), dst_path)

        if revision_module:
            rev = "dev"
            if revision_file:
                with open(revision_file, encoding="utf-8") as rf:
                    text = rf.read().strip()
                    if text:
                        rev = text
            rev_dst = os.path.join(stage_dir, revision_module)
            os.makedirs(os.path.dirname(rev_dst), exist_ok=True)
            with open(rev_dst, "w", encoding="utf-8") as wf:
                wf.write(f"REVISION: str = {rev!r}\n")

        _compile_stage(base_path, stage_dir, site_packages_prefix, tmp_home)

        for dirpath, dirnames, filenames in os.walk(stage_dir):
            dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
            rel_dir = os.path.relpath(dirpath, stage_dir)
            for fname in sorted(filenames):
                if fname.endswith(".py"):
                    pyc_path = os.path.join(dirpath, fname + "c")
                    if not os.path.exists(pyc_path):
                        raise RuntimeError(f"Expected compiled bytecode missing for {fname}")
                    continue
                full_path = os.path.join(dirpath, fname)
                rel = fname if rel_dir == "." else os.path.join(rel_dir, fname)
                arc_name = site_packages_prefix + rel.replace(os.sep, "/")
                with open(full_path, "rb") as f:
                    entries[arc_name] = _deflate_entry(arc_name, f.read())


def _cmd_base(manifest_path: str) -> int:
    with open(manifest_path, encoding="utf-8") as mf:
        spec = json.load(mf)
    prefix, _lib_prefix, entries = _read_raw_zip(
        spec["base"], strip_stdlib_prefixes=spec["strip_stdlib_prefixes"]
    )
    entries.setdefault(".args", _deflate_entry(".args", b"-I\n"))
    _write_raw_zip(spec["output"], prefix, entries, executable=True)
    return 0


def _cmd_layer(manifest_path: str) -> int:
    with open(manifest_path, encoding="utf-8") as mf:
        spec = json.load(mf)
    _prefix, lib_prefix, _base_entries = _read_raw_zip(spec["base"])
    site_packages_prefix = lib_prefix + "site-packages/"
    layer_entries: dict[str, _RawZipEntry] = {}
    _compile_spec_entries(spec["base"], site_packages_prefix, spec, layer_entries)
    _write_raw_zip(spec["output"], b"", layer_entries, executable=False, verify_zip=False)
    return 0


def _cmd_pack(manifest_path: str) -> int:
    with open(manifest_path, encoding="utf-8") as mf:
        spec = json.load(mf)
    base_path: str = spec["base"]
    output_path: str = spec["output"]
    entry_module: str = spec["entry_module"]
    prefix, lib_prefix, entries = _read_raw_zip(
        base_path, strip_stdlib_prefixes=spec.get("strip_stdlib_prefixes") or None
    )
    for layer_path in spec.get("layers", []):
        _lp, _ll, layer_entries = _read_raw_zip(layer_path, detect_lib_prefix=False)
        entries.update(layer_entries)

    site_packages_prefix = lib_prefix + "site-packages/"
    _compile_spec_entries(base_path, site_packages_prefix, spec, entries)
    entries[".args"] = _deflate_entry(".args", f"-I\n-m\n{entry_module}\n".encode())
    _write_raw_zip(output_path, prefix, entries, executable=True)
    return 0


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: pack_cosmo_ape.py <base|layer|pack> <manifest.json>", file=sys.stderr)
        return 2
    mode, manifest = sys.argv[1], sys.argv[2]
    if mode == "base":
        return _cmd_base(manifest)
    if mode == "layer":
        return _cmd_layer(manifest)
    if mode == "pack":
        return _cmd_pack(manifest)
    print(f"unknown mode: {mode}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
