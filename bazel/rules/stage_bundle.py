"""Stages declared files and directories into a single deterministic Bazel tree artifact."""

import hashlib
import json
import os
import shutil
import stat
import sys


def copy_file(src: str, dst: str) -> None:
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copy2(src, dst)


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def write_sha256sums(root: str) -> None:
    entries: list[tuple[str, str]] = []
    for dirpath, _, filenames in os.walk(root):
        for name in sorted(filenames):
            if name == "SHA256SUMS":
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


def main() -> None:
    spec_path = sys.argv[1]
    out_dir = sys.argv[2]
    with open(spec_path, encoding="utf-8") as f:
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

    if spec.get("sha256sums", False):
        write_sha256sums(out_dir)


if __name__ == "__main__":
    main()
