#!/usr/bin/env python3
"""Deterministically repacks a Cosmopolitan Python Fat APE with application bytecode."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

_ZIP_TIMESTAMP = (1980, 1, 1, 0, 0, 0)
_TOP_LEVEL_STRIP_PREFIXES = (
    "share/man/",
    "usr/share/terminfo/",
)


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
    res = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(
            f"cosmo-python compileall failed (exit {res.returncode}):\n{res.stdout}\n{res.stderr}"
        )


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: pack_cosmo_ape.py <manifest.json>", file=sys.stderr)
        return 2

    with open(sys.argv[1], "r", encoding="utf-8") as mf:
        spec = json.load(mf)

    base_path: str = spec["base"]
    output_path: str = spec["output"]
    entry_module: str = spec["entry_module"]
    strip_stdlib_prefixes: list[str] = spec["strip_stdlib_prefixes"]

    with open(base_path, "rb") as bf:
        base_raw = bf.read()

    entries: dict[str, bytes | None] = {}
    with zipfile.ZipFile(base_path, "r") as zf:
        infos = zf.infolist()
        if not infos:
            raise RuntimeError(f"{base_path}: empty ZIP archive")
        prefix_end = min(i.header_offset for i in infos)
        if base_raw[prefix_end : prefix_end + 4] != b"PK\x03\x04":
            raise RuntimeError(
                f"{base_path}: expected ZIP local header at offset {prefix_end}, "
                f"got {base_raw[prefix_end:prefix_end + 4]!r}"
            )
        lib_prefix = _detect_lib_prefix([i.filename for i in infos])
        site_packages_prefix = lib_prefix + "site-packages/"

        for info in infos:
            name = info.filename
            if _should_strip(name, lib_prefix, strip_stdlib_prefixes):
                continue
            if name.endswith("/"):
                entries[name] = None
            else:
                entries[name] = zf.read(name)

    with tempfile.TemporaryDirectory(prefix="cosmo-pack-") as tmp_dir:
        stage_dir = os.path.join(tmp_dir, "stage")
        tmp_home = os.path.join(tmp_dir, "home")
        os.makedirs(stage_dir, exist_ok=True)
        os.makedirs(tmp_home, exist_ok=True)

        for root in spec["site_package_roots"]:
            _copy_tree_filtered(root, stage_dir, skip_pyi=True, skip_dist_info=True)

        for gen_dir in spec["generated_dirs"]:
            _copy_tree_filtered(
                gen_dir,
                stage_dir,
                skip_pyi=True,
                skip_dist_info=True,
                ensure_init_py=True,
            )

        for src_path, rel_path in spec["srcs"]:
            dst_path = os.path.join(stage_dir, rel_path)
            os.makedirs(os.path.dirname(dst_path), exist_ok=True)
            shutil.copyfile(src_path, dst_path)

        revision_file: str = spec.get("revision_file", "")
        revision_module: str = spec.get("revision_module", "")
        if revision_module:
            rev = "dev"
            if revision_file:
                with open(revision_file, "r", encoding="utf-8") as rf:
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
                    entries[arc_name] = f.read()

    entries[".args"] = f"-I\n-m\n{entry_module}\n".encode("utf-8")

    # Cosmopolitan zipos requires explicit directory entries for every directory prefix.
    parent_dirs: set[str] = set()
    for name in list(entries.keys()):
        parts = name.rstrip("/").split("/")
        for depth in range(1, len(parts)):
            parent_dirs.add("/".join(parts[:depth]) + "/")
    for d in parent_dirs:
        entries.setdefault(d, None)

    os.makedirs(os.path.dirname(os.path.abspath(output_path)), exist_ok=True)
    with open(output_path, "wb") as out:
        out.write(base_raw[:prefix_end])
        with zipfile.ZipFile(
            out,
            "w",
            compression=zipfile.ZIP_DEFLATED,
            compresslevel=9,
        ) as zout:
            for name in sorted(entries.keys()):
                content = entries[name]
                zi = zipfile.ZipInfo(name, date_time=_ZIP_TIMESTAMP)
                if content is None:
                    zi.compress_type = zipfile.ZIP_STORED
                    zi.external_attr = (0o40755 << 16) | 0x10
                    zout.writestr(zi, b"")
                else:
                    zi.compress_type = zipfile.ZIP_DEFLATED
                    zi.external_attr = 0o100644 << 16
                    zout.writestr(zi, content)

    os.chmod(output_path, 0o755)
    with zipfile.ZipFile(output_path, "r") as zchk:
        bad = zchk.testzip()
        if bad is not None:
            raise RuntimeError(f"{output_path}: corrupted ZIP entry {bad}")
        if ".args" not in zchk.namelist():
            raise RuntimeError(f"{output_path}: missing .args entry")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
