"""Verifies SHA-1 and extracts only the slim Linux x86_64 LLVM prebuilt tree from an Android NDK zip."""

from __future__ import annotations

import fnmatch
import json
import os
import sys
from collections.abc import Mapping, Sequence

from bazel.toolchains.archive_extract import extract_zip_entries, verify_sha1

MARKER = "/toolchains/llvm/prebuilt/linux-x86_64/"


class _SlimExcludes:
    def __init__(self, spec: Mapping[str, Sequence[str]], min_sdk: str) -> None:
        self.min_sdk = min_sdk
        self.excluded_prefixes = tuple(
            [f"{d}/" for d in spec["top_level_dirs"]]
            + [f"lib/{triple}/" for triple in spec["cross_triples"]]
            + [f"{lib_dir}/{d}/" for lib_dir in ("lib", "lib64") for d in spec["lib_dirs"]]
            + [f"sysroot/usr/lib/{arch}/" for arch in spec["sysroot_arch_dirs"]]
        )
        self.excluded_globs = tuple(
            [f"bin/{pat}" for pat in spec["bin_globs"]]
            + [
                pat
                for lib_dir in ("lib", "lib64")
                for g in spec["lib_dir_globs"]
                for pat in (f"{lib_dir}/{g}", f"{lib_dir}/{g}/*")
            ]
            + [f"{lib_dir}/{pat}" for lib_dir in ("lib", "lib64") for pat in spec["lib_globs"]]
            + [
                f"{lib_dir}/clang/*/lib/linux/{arch}/*"
                for lib_dir in ("lib", "lib64")
                for arch in spec["clang_rt_arch_dirs"]
            ]
            + [
                f"{lib_dir}/clang/*/lib/linux/{pat}"
                for lib_dir in ("lib", "lib64")
                for pat in spec["clang_rt_arch_globs"]
            ]
        )
        self.excluded_basename_globs = tuple(spec["clang_rt_basename_globs"])

    def is_excluded(self, rel: str) -> bool:
        for prefix in self.excluded_prefixes:
            if rel.startswith(prefix):
                return True
        if rel.startswith("sysroot/usr/lib/aarch64-linux-android/"):
            parts = rel.split("/")
            if len(parts) >= 5 and parts[4].isdigit() and parts[4] != self.min_sdk:
                return True
        for pat in self.excluded_globs:
            if fnmatch.fnmatch(rel, pat):
                return True
        if "/clang/" in rel and "/lib/linux/" in rel:
            base = os.path.basename(rel)
            for pat in self.excluded_basename_globs:
                if fnmatch.fnmatch(base, pat):
                    return True
        return False


def main() -> None:
    if len(sys.argv) != 6:
        raise RuntimeError(
            "Usage: extract_linux_ndk.py <ndk.zip> <sha1> <out_dir> <slim_excludes.json> <min_sdk>"
        )
    zip_path, expected_sha1, out_dir, excludes_path, min_sdk = sys.argv[1:6]
    verify_sha1(zip_path, expected_sha1)

    with open(excludes_path, encoding="utf-8") as f:
        spec: dict[str, list[str]] = json.load(f)
    excludes = _SlimExcludes(spec, min_sdk)

    def map_entry(name: str) -> str | None:
        idx = name.find(MARKER)
        if idx < 0:
            return None
        rel = name[idx + len(MARKER) :]
        if not rel or rel.endswith("/") or excludes.is_excluded(rel):
            return None
        return rel

    extracted = extract_zip_entries(zip_path, out_dir, entry_mapper=map_entry)
    if extracted == 0:
        raise RuntimeError(f"No linux-x86_64 prebuilt files found in {zip_path}")


if __name__ == "__main__":
    main()
