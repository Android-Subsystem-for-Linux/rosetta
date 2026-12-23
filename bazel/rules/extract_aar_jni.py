"""Extracts JNI shared libraries and optional files or headers from an Android AAR."""

from __future__ import annotations

import argparse
import os
import zipfile


def _parse_mapping(spec: str) -> tuple[str, str]:
    key, sep, dst = spec.partition("=")
    if not sep or not key or not dst:
        raise ValueError(f"expected NAME=PATH mapping, got: {spec!r}")
    return key, dst


def _validate_rel_path(path: str, kind: str) -> None:
    if not path or path.startswith("/") or "\\" in path or ".." in path.split("/"):
        raise RuntimeError(f"unsafe {kind} path in AAR: {path}")


def _write_member(zf: zipfile.ZipFile, member: str, dst: str) -> None:
    try:
        info = zf.getinfo(member)
    except KeyError as exc:
        raise RuntimeError(f"entry not found in AAR: {member}") from exc
    if info.is_dir():
        raise RuntimeError(f"expected file entry in AAR, got directory: {member}")
    parent = os.path.dirname(dst)
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(dst, "wb") as out:
        out.write(zf.read(info))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("aar", help="Path to input .aar archive")
    parser.add_argument("abi", help="Android ABI under jni/<abi>/")
    parser.add_argument(
        "--lib",
        action="append",
        default=[],
        help="Mapping <lib_basename>=<output_path> under jni/<abi>/",
    )
    parser.add_argument(
        "--extra",
        action="append",
        default=[],
        help="Mapping <zip_entry>=<output_path> for non-JNI AAR files",
    )
    parser.add_argument(
        "--headers-dir",
        default=None,
        help="Optional output directory for AAR headers/ tree",
    )
    args = parser.parse_args()

    libs = [_parse_mapping(item) for item in args.lib]
    extras = [_parse_mapping(item) for item in args.extra]

    with zipfile.ZipFile(args.aar, "r") as zf:
        for lib_name, dst in libs:
            _validate_rel_path(lib_name, "JNI library")
            _write_member(zf, f"jni/{args.abi}/{lib_name}", dst)

        for entry_path, dst in extras:
            _validate_rel_path(entry_path, "extra file")
            _write_member(zf, entry_path, dst)

        if args.headers_dir is not None:
            os.makedirs(args.headers_dir, exist_ok=True)
            header_count = 0
            prefix = "headers/"
            for info in zf.infolist():
                if info.filename.startswith(prefix) and not info.is_dir():
                    rel = info.filename[len(prefix) :]
                    _validate_rel_path(rel, "header")
                    dst = os.path.join(args.headers_dir, rel)
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    with open(dst, "wb") as out:
                        out.write(zf.read(info))
                    header_count += 1
            if header_count == 0:
                raise RuntimeError(f"no headers found in AAR under: {prefix}")


if __name__ == "__main__":
    main()
