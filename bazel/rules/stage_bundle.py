"""Stages declared files and directories into a single deterministic Bazel tree artifact."""

import hashlib
import json
import os
import shutil
import stat
import sys


def copy_file(src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copy2(src, dst)


def normalize_empty_dir(rel):
    if "\\" in rel:
        raise RuntimeError(f"invalid empty_dir path (backslash not allowed): {rel!r}")
    norm = rel.strip("/")
    parts = norm.split("/") if norm else []
    if not parts or any(part in ("", ".", "..") for part in parts):
        raise RuntimeError(f"invalid empty_dir path: {rel!r}")
    return "/".join(parts)


def write_declared_metadata(root, executables, executable_prefixes, symlinks, empty_dirs):
    dir_execs = {}
    dir_links = {}
    empty_dir_set = {normalize_empty_dir(rel) for rel in empty_dirs}

    for rel in executables:
        norm = rel.strip("/")
        full = os.path.join(root, norm)
        if not os.path.isfile(full):
            raise RuntimeError(f"declared executable does not exist: {rel}")
        dir_rel = os.path.dirname(norm)
        dir_execs.setdefault(dir_rel, set()).add(os.path.basename(norm))

    if executable_prefixes:
        for dirpath, _, filenames in os.walk(root):
            for name in sorted(filenames):
                if name == ".metadata":
                    continue
                full = os.path.join(dirpath, name)
                rel = os.path.relpath(full, root).replace(os.sep, "/")
                if any(rel.startswith(prefix) for prefix in executable_prefixes):
                    dir_rel = os.path.dirname(rel)
                    dir_execs.setdefault(dir_rel, set()).add(name)

    for rel, target in symlinks.items():
        norm = rel.strip("/")
        dir_rel = os.path.dirname(norm)
        dir_links.setdefault(dir_rel, {})[os.path.basename(norm)] = target

    for dir_rel in sorted(set(dir_execs) | set(dir_links) | empty_dir_set):
        dirpath = os.path.join(root, dir_rel) if dir_rel else root
        os.makedirs(dirpath, exist_ok=True)
        meta_path = os.path.join(dirpath, ".metadata")
        existing = {}
        if os.path.isfile(meta_path):
            with open(meta_path, "r", encoding="utf-8") as f:
                existing = json.load(f)
        merged_execs = sorted(set(existing.get("executables", [])) | dir_execs.get(dir_rel, set()))
        merged_links = dict(existing.get("symlinks", {}))
        merged_links.update(dir_links.get(dir_rel, {}))
        payload = {}
        if merged_execs:
            payload["executables"] = merged_execs
        if merged_links:
            payload["symlinks"] = dict(sorted(merged_links.items()))
        if not payload and dir_rel not in empty_dir_set:
            continue
        with open(meta_path, "w", encoding="utf-8", newline="\n") as f:
            json.dump(payload, f, indent=2, sort_keys=True)
            f.write("\n")
        os.chmod(meta_path, stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def write_sha256sums(root):
    entries = []
    for dirpath, _, filenames in os.walk(root):
        for name in sorted(filenames):
            if name in (".metadata", "SHA256SUMS"):
                continue
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            entries.append((rel, full))
    entries.sort()
    sums_path = os.path.join(root, "SHA256SUMS")
    with open(sums_path, "w", encoding="utf-8", newline="\n") as f:
        for rel, full in entries:
            f.write(f"{sha256_file(full)}  {rel}\n")
    os.chmod(sums_path, stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)


def main():
    spec_path = sys.argv[1]
    out_dir = sys.argv[2]
    with open(spec_path, "r", encoding="utf-8") as f:
        spec = json.load(f)

    os.makedirs(out_dir, exist_ok=True)

    for src, rel in spec.get("files", []):
        copy_file(src, os.path.join(out_dir, rel))

    for src_root, prefix in spec.get("trees", []):
        base = os.path.join(out_dir, prefix) if prefix else out_dir
        if os.path.isdir(src_root):
            for dirpath, _, filenames in os.walk(src_root):
                for name in sorted(filenames):
                    full = os.path.join(dirpath, name)
                    rel = os.path.relpath(full, src_root)
                    copy_file(full, os.path.join(base, rel))
        else:
            copy_file(src_root, os.path.join(base, os.path.basename(src_root)))

    executables = spec.get("executables", [])
    executable_prefixes = spec.get("executable_prefixes", [])
    symlinks = spec.get("symlinks", {})
    empty_dirs = spec.get("empty_dirs", [])
    if executables or executable_prefixes or symlinks or empty_dirs:
        write_declared_metadata(out_dir, executables, executable_prefixes, symlinks, empty_dirs)

    if spec.get("sha256sums", False):
        write_sha256sums(out_dir)


if __name__ == "__main__":
    main()
