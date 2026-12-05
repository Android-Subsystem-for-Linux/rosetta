"""Packs guest/xta64 payload (boot, etc/box64rc, licenses/box64, SHA256SUMS)."""

import hashlib
import json
import os
import shutil
import sys


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def main():
    boot_src, rc_src, license_src, out_dir = sys.argv[1:5]
    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    os.makedirs(os.path.join(out_dir, "etc"), exist_ok=True)
    os.makedirs(os.path.join(out_dir, "licenses"), exist_ok=True)

    boot_dst = os.path.join(out_dir, "boot")
    shutil.copyfile(boot_src, boot_dst)
    os.chmod(boot_dst, 0o755)

    rc_dst = os.path.join(out_dir, "etc", "box64rc")
    shutil.copyfile(rc_src, rc_dst)
    os.chmod(rc_dst, 0o644)

    lic_dst = os.path.join(out_dir, "licenses", "box64")
    shutil.copyfile(license_src, lic_dst)
    os.chmod(lic_dst, 0o644)

    entries = [
        ("boot", boot_dst),
        ("etc/box64rc", rc_dst),
        ("licenses/box64", lic_dst),
    ]
    entries.sort()
    with open(os.path.join(out_dir, "SHA256SUMS"), "w", encoding="utf-8") as f:
        for rel, full in entries:
            f.write(f"{sha256_file(full)}  {rel}\n")

    meta_path = os.path.join(out_dir, ".metadata")
    with open(meta_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump({"executables": ["boot"]}, f, indent=2, sort_keys=True)
        f.write("\n")
    os.chmod(meta_path, 0o644)


if __name__ == "__main__":
    main()
