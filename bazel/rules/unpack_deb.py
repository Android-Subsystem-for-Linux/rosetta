#!/usr/bin/env python3
"""Extracts Debian `.deb` packages without requiring host `dpkg-deb` or `ar`.

Supports two modes:
- `sysroot`: builds a usrmerged cross-compilation sysroot with relative symlinks.
- `members`: extracts declared `<deb_name>!<tar_path> -> <dest>` files and writes SHA256SUMS.
"""

import hashlib
import io
import json
import os
import stat
import sys
import tarfile


def read_deb_data_tar(deb_path):
    """Yields (member_name, raw_bytes) for the data.tar* entry inside an ar `.deb` archive."""
    with open(deb_path, "rb") as f:
        magic = f.read(8)
        if magic != b"!<arch>\n":
            raise RuntimeError(f"{deb_path}: invalid ar archive magic {magic!r}")
        while True:
            header = f.read(60)
            if not header:
                break
            if len(header) < 60:
                raise RuntimeError(f"{deb_path}: truncated ar header")
            name = header[:16].decode("ascii").strip().rstrip("/")
            size = int(header[48:58].decode("ascii").strip())
            if name in ("data.tar.xz", "data.tar.gz", "data.tar"):
                data = f.read(size)
                return name, data
            f.seek(size + (size & 1), os.SEEK_CUR)
    raise RuntimeError(f"{deb_path}: missing supported data.tar payload")


def open_tar(name, data):
    mode = "r:xz" if name.endswith(".xz") else ("r:gz" if name.endswith(".gz") else "r:")
    return tarfile.open(fileobj=io.BytesIO(data), mode=mode)


def normalize_usrmerge(raw):
    cleaned = raw.lstrip("./").lstrip("/").rstrip("/")
    if not cleaned or cleaned == ".":
        return None
    for prefix in ("lib", "lib64", "bin", "sbin"):
        if cleaned == prefix:
            return f"usr/{prefix}"
        if cleaned.startswith(prefix + "/"):
            return f"usr/{cleaned}"
    return cleaned


def should_extract_sysroot(rel):
    if rel in ("usr", "usr/include", "usr/lib", "usr/lib64", "usr/share", "usr/share/pkgconfig", "usr/share/doc"):
        return True
    if rel.startswith(("usr/include/", "usr/lib/", "usr/lib64/", "usr/share/pkgconfig/")):
        return True
    if rel.startswith("usr/share/doc/"):
        rest = rel[len("usr/share/doc/"):]
        return rest.endswith("/copyright") or "/" not in rest
    return False


def resolve_within(root, rel, pkg):
    resolved = os.path.normpath(os.path.join(root, rel))
    if resolved != root and not resolved.startswith(root + os.sep):
        raise RuntimeError(f"{pkg}: path escapes root: {rel}")
    return resolved


def extract_sysroot(debs, out_dir, extra_symlinks=None):
    root = os.path.realpath(out_dir)
    for d in ("usr/lib", "usr/lib64", "usr/include", "usr/bin", "usr/sbin"):
        os.makedirs(os.path.join(root, d), exist_ok=True)
    for top in ("lib", "lib64", "bin", "sbin"):
        link_path = os.path.join(root, top)
        if os.path.lexists(link_path):
            os.unlink(link_path)
        os.symlink(f"usr/{top}", link_path)

    for deb_name, deb_path in sorted(debs.items()):
        tar_name, raw = read_deb_data_tar(deb_path)
        with open_tar(tar_name, raw) as tf:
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
                    if os.path.lexists(target):
                        os.unlink(target)
                    with tf.extractfile(member) as src_f, open(target, "wb") as dst_f:
                        dst_f.write(src_f.read())
                    mode = 0o755 if (member.mode & 0o111) else 0o644
                    os.chmod(target, mode)

    for link_rel, target_rel in sorted((extra_symlinks or {}).items()):
        link_path = resolve_within(root, link_rel, "extra_symlinks")
        os.makedirs(os.path.dirname(link_path), exist_ok=True)
        if os.path.lexists(link_path):
            os.unlink(link_path)
        os.symlink(target_rel, link_path)


def extract_members(debs, members_map, out_dir, executable_prefixes, write_sha256sums):
    root = os.path.realpath(out_dir)
    os.makedirs(root, exist_ok=True)
    written = []
    for deb_name, deb_path in sorted(debs.items()):
        prefix = deb_name + "!"
        wanted = {k[len(prefix):]: v for k, v in members_map.items() if k.startswith(prefix)}
        if not wanted:
            continue
        tar_name, raw = read_deb_data_tar(deb_path)
        with open_tar(tar_name, raw) as tf:
            for member in tf.getmembers():
                norm = member.name.lstrip("./")
                dest_rel = wanted.pop(norm, None)
                if dest_rel is None:
                    continue
                if not member.isfile():
                    raise RuntimeError(f"{deb_name}: {member.name} is not a regular file")
                target = resolve_within(root, dest_rel, deb_name)
                os.makedirs(os.path.dirname(target), exist_ok=True)
                with tf.extractfile(member) as src_f, open(target, "wb") as dst_f:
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


def main():
    spec_path = sys.argv[1]
    with open(spec_path, "r", encoding="utf-8") as f:
        spec = json.load(f)
    mode = spec["mode"]
    if mode == "sysroot":
        extract_sysroot(spec["debs"], spec["out_dir"], spec.get("extra_symlinks"))
    elif mode == "members":
        extract_members(
            spec["debs"],
            spec["members"],
            spec["out_dir"],
            spec.get("executable_prefixes", []),
            spec.get("write_sha256sums", False),
        )
    else:
        raise RuntimeError(f"unsupported mode: {mode}")


if __name__ == "__main__":
    main()
