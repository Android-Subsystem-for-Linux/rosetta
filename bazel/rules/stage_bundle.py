"""Stages declared files and directories into a single deterministic Bazel tree artifact."""

import json
import os
import shutil
import sys


def copy_file(src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copy2(src, dst)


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


if __name__ == "__main__":
    main()
