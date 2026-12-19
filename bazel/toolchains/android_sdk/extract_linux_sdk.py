#!/usr/bin/env python3
"""Verifies SHA-1 digests and extracts Android SDK platform and Linux build-tools archives for RBE."""

from __future__ import annotations

import sys

from bazel.toolchains.archive_extract import extract_zip_entries, verify_sha1


def main() -> int:
    if len(sys.argv) != 7:
        sys.exit(
            "Usage: extract_linux_sdk.py <platform.zip> <platform_sha1> <platform_dest> "
            "<build_tools.zip> <build_tools_sha1> <build_tools_dest>"
        )
    plat_zip, plat_sha1, plat_dest, bt_zip, bt_sha1, bt_dest = sys.argv[1:7]
    verify_sha1(plat_zip, plat_sha1)
    verify_sha1(bt_zip, bt_sha1)
    if extract_zip_entries(plat_zip, plat_dest, strip_single_top_dir=True) == 0:
        raise RuntimeError(f"No files extracted from {plat_zip}")
    if extract_zip_entries(bt_zip, bt_dest, strip_single_top_dir=True) == 0:
        raise RuntimeError(f"No files extracted from {bt_zip}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
