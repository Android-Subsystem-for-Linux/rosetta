#!/usr/bin/env python3
"""Stages uncompressed Debian `data.tar` payloads into Bazel external repositories.

`.deb` (`ar`) extraction and `.xz`/`.zst`/`.gz`/`.bz2` decompression happen natively in
`deb_packages.bzl` via Bazel's built-in extractors, so this script only reads plain tar streams
and does not require optional Python compression extensions such as `_lzma`.

Supports two modes:
- `sysroot`: builds a usrmerged cross-compilation sysroot with relative symlinks.
- `members`: extracts declared `<deb_name>!<tar_path> -> <dest>` files and writes SHA256SUMS.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import tarfile
from collections.abc import Mapping, Sequence


def normalize_usrmerge(raw: str) -> str | None:
    cleaned = raw.removeprefix("./").lstrip("/").rstrip("/")
    if not cleaned or cleaned == ".":
        return None
    for prefix in ("lib", "lib64", "bin", "sbin"):
        if cleaned == prefix:
            return f"usr/{prefix}"
        if cleaned.startswith(prefix + "/"):
            return f"usr/{cleaned}"
    return cleaned


def should_extract_sysroot(rel: str) -> bool:
    if rel in (
        "usr",
        "usr/include",
        "usr/lib",
        "usr/lib64",
        "usr/share",
        "usr/share/pkgconfig",
        "usr/share/doc",
    ):
        return True
    if rel.startswith(("usr/include/", "usr/lib/", "usr/lib64/", "usr/share/pkgconfig/")):
        return True
    if rel.startswith("usr/share/doc/"):
        rest = rel[len("usr/share/doc/") :]
        return rest.endswith("/copyright") or "/" not in rest
    return False


def resolve_within(root: str, rel: str, pkg: str) -> str:
    resolved = os.path.normpath(os.path.join(root, rel))
    if resolved != root and not resolved.startswith(root + os.sep):
        raise RuntimeError(f"{pkg}: path escapes root: {rel}")
    return resolved


def extract_sysroot(
    tars: Mapping[str, str],
    out_dir: str,
    extra_symlinks: Mapping[str, str] | None = None,
) -> None:
    root = os.path.realpath(out_dir)
    for d in ("usr/lib", "usr/lib64", "usr/include", "usr/bin", "usr/sbin"):
        os.makedirs(os.path.join(root, d), exist_ok=True)
    for top in ("lib", "lib64", "bin", "sbin"):
        link_path = os.path.join(root, top)
        if os.path.lexists(link_path):
            os.unlink(link_path)
        os.symlink(f"usr/{top}", link_path)

    for deb_name, tar_path in sorted(tars.items()):
        with tarfile.open(tar_path, "r:") as tf:
            for member in tf.getmembers():
                rel = normalize_usrmerge(member.name)
                if not rel or not should_extract_sysroot(rel):
                    continue
                target = resolve_within(root, rel, deb_name)
                if member.isdir():
                    os.makedirs(target, exist_ok=True)
                elif member.issym():
                    os.makedirs(os.path.dirname(target), exist_ok=True)
                    if os.path.lexists(target):
                        os.unlink(target)
                    raw_link = member.linkname
                    if raw_link.startswith("/"):
                        norm = normalize_usrmerge(raw_link) or "usr"
                        dest = resolve_within(root, norm, deb_name)
                        link_target = os.path.relpath(dest, os.path.dirname(target))
                    else:
                        link_target = raw_link
                    os.symlink(link_target, target)
                elif member.islnk():
                    linked = normalize_usrmerge(member.linkname)
                    if not linked:
                        continue
                    src = resolve_within(root, linked, deb_name)
                    os.makedirs(os.path.dirname(target), exist_ok=True)
                    if os.path.lexists(target):
                        os.unlink(target)
                    os.link(src, target)
                elif member.isfile():
                    os.makedirs(os.path.dirname(target), exist_ok=True)
                    if os.path.islink(target):
                        os.unlink(target)
                    elif os.path.exists(target):
                        os.chmod(target, 0o644)
                    extracted = tf.extractfile(member)
                    if extracted is None:
                        raise RuntimeError(f"{deb_name}: failed to extract {member.name}")
                    with extracted as src_f, open(target, "wb") as dst_f:
                        dst_f.write(src_f.read())
                    mode = 0o755 if (member.mode & 0o111) else 0o644
                    os.chmod(target, mode)

    for link_rel, target_rel in sorted((extra_symlinks or {}).items()):
        link_path = resolve_within(root, link_rel, "extra_symlinks")
        os.makedirs(os.path.dirname(link_path), exist_ok=True)
        if os.path.lexists(link_path):
            os.unlink(link_path)
        os.symlink(target_rel, link_path)


def extract_members(
    tars: Mapping[str, str],
    members_map: Mapping[str, str],
    out_dir: str,
    executable_prefixes: Sequence[str],
    write_sha256sums: bool,
) -> None:
    root = os.path.realpath(out_dir)
    os.makedirs(root, exist_ok=True)
    written: list[tuple[str, str]] = []
    for deb_name, tar_path in sorted(tars.items()):
        prefix = deb_name + "!"
        wanted = {k[len(prefix) :]: v for k, v in members_map.items() if k.startswith(prefix)}
        if not wanted:
            continue
        with tarfile.open(tar_path, "r:") as tf:
            for member in tf.getmembers():
                norm = member.name.removeprefix("./").lstrip("/")
                dest_rel = wanted.pop(norm, None)
                if dest_rel is None:
                    continue
                if not member.isfile():
                    raise RuntimeError(f"{deb_name}: {member.name} is not a regular file")
                target = resolve_within(root, dest_rel, deb_name)
                os.makedirs(os.path.dirname(target), exist_ok=True)
                extracted = tf.extractfile(member)
                if extracted is None:
                    raise RuntimeError(f"{deb_name}: failed to extract {member.name}")
                with extracted as src_f, open(target, "wb") as dst_f:
                    data = src_f.read()
                    dst_f.write(data)
                is_exec = bool(member.mode & 0o111) or any(
                    dest_rel.startswith(p) for p in executable_prefixes
                )
                os.chmod(target, 0o755 if is_exec else 0o644)
                written.append((dest_rel, hashlib.sha256(data).hexdigest()))
        if wanted:
            raise RuntimeError(f"{deb_name}: missing expected members {sorted(wanted.keys())}")

    if write_sha256sums:
        written.sort(key=lambda item: item[0])
        sums_path = os.path.join(root, "SHA256SUMS")
        with open(sums_path, "w", encoding="utf-8", newline="\n") as f:
            for rel, digest in written:
                f.write(f"{digest}  {rel}\n")


def main() -> None:
    spec_path = sys.argv[1]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)
    mode = spec["mode"]
    if mode == "sysroot":
        extract_sysroot(spec["tars"], spec["out_dir"], spec.get("extra_symlinks"))
    elif mode == "members":
        extract_members(
            spec["tars"],
            spec["members"],
            spec["out_dir"],
            spec.get("executable_prefixes", []),
            spec.get("write_sha256sums", False),
        )
    else:
        raise RuntimeError(f"unsupported mode: {mode}")


if __name__ == "__main__":
    main()
