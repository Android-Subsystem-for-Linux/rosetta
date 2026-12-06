#!/usr/bin/env python3
"""Generic invariant-driven Android App Bundle (.aab) contract auditor."""

import argparse
import os
import struct
import subprocess
import sys
import zipfile


def check_elf_16k(name: str, data: bytes) -> None:
    if data[:4] != b"\x7fELF" or data[4] != 2:
        sys.exit(f"Not an ELF64 binary: {name}")
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 54)
    loads = 0
    for i in range(e_phnum):
        p_type, _, _, _, _, _, _, p_align = struct.unpack_from(
            "<IIQQQQQQ", data, e_phoff + i * e_phentsize
        )
        if p_type == 1:
            loads += 1
            if p_align < 0x4000:
                sys.exit(f"{name}: PT_LOAD p_align 0x{p_align:x} < 0x4000")
    if loads == 0:
        sys.exit(f"{name}: no PT_LOAD segments")


def collect_expected_dir_assets(specs: list[str]) -> list[str]:
    expected = []
    for spec in specs:
        prefix, root = spec.split("=", 1)
        norm_prefix = prefix.strip("/")
        for dirpath, _, filenames in os.walk(root):
            for fname in sorted(filenames):
                rel = os.path.relpath(os.path.join(dirpath, fname), root).replace("\\", "/")
                apk_rel = f"assets/{norm_prefix}/{rel}" if norm_prefix else f"assets/{rel}"
                expected.append(apk_rel)
    return expected


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--aab", required=True)
    p.add_argument("--bundletool", required=True)
    p.add_argument("--jarsigner", default="")
    p.add_argument("--expected-so", action="append", default=[])
    p.add_argument("--expected-stored-asset", action="append", default=[])
    p.add_argument("--expected-stored-asset-dir", action="append", default=[])
    p.add_argument("--required-nonempty-entry", action="append", default=[])
    p.add_argument("--require-baseline-profile", action="store_true")
    p.add_argument("--out-report", default="")
    args = p.parse_args()

    val = subprocess.run(
        [args.bundletool, "validate", f"--bundle={args.aab}"],
        capture_output=True,
        text=True,
    )
    if val.returncode != 0:
        sys.exit(f"bundletool validate failed:\n{val.stdout}\n{val.stderr}")

    if args.jarsigner:
        verify = subprocess.run(
            [args.jarsigner, "-J-Duser.language=en", "-J-Duser.country=US", "-verify", args.aab],
            capture_output=True,
            text=True,
            check=True,
        )
        if "jar verified." not in verify.stdout:
            sys.exit(f"AAB JAR signature verification failed:\n{verify.stdout}\n{verify.stderr}")

    expected_assets = list(args.expected_stored_asset) + collect_expected_dir_assets(
        args.expected_stored_asset_dir
    )

    with zipfile.ZipFile(args.aab, "r") as zf:
        names = set(zf.namelist())
        for req in ("BundleConfig.pb", "base/manifest/AndroidManifest.xml", "base/resources.pb"):
            if req not in names:
                sys.exit(f"AAB missing required entry: {req}")

        dexes = sorted(k for k in names if k.startswith("base/dex/classes") and k.endswith(".dex"))
        if not dexes:
            sys.exit("AAB contains no base/dex/classes*.dex")

        all_sos = sorted(k for k in names if k.startswith("base/lib/") and k.endswith(".so"))
        for so in args.expected_so:
            aab_so = f"base/{so}"
            if aab_so not in names:
                sys.exit(f"AAB missing build-declared native library: {aab_so}")
        for so in all_sos:
            check_elf_16k(so, zf.read(so))

        for asset in expected_assets:
            aab_asset = f"base/{asset}"
            if aab_asset not in names:
                sys.exit(f"AAB missing build-declared asset: {aab_asset}")

        for entry in args.required_nonempty_entry:
            aab_entry = entry if entry.startswith("base/") else f"base/root/{entry}"
            if aab_entry not in names:
                sys.exit(f"AAB missing required entry: {aab_entry}")
            if not zf.read(aab_entry).strip():
                sys.exit(f"AAB required entry is empty: {aab_entry}")

        if args.require_baseline_profile:
            for rel, magic in (
                ("BUNDLE-METADATA/com.android.tools.build.profiles/baseline.prof", b"pro\x00"),
                ("BUNDLE-METADATA/com.android.tools.build.profiles/baseline.profm", b"prm\x00"),
            ):
                if rel not in names:
                    sys.exit(f"AAB missing ART baseline profile metadata: {rel}")
                data = zf.read(rel)
                if len(data) <= 8 or data[:4] != magic:
                    sys.exit(f"Invalid ART profile header in {rel}: {data[:4]!r}")

    summary = (
        f"OK: audited {args.aab} ({len(all_sos)} 16KB .so, "
        f"{len(expected_assets)} build-derived assets, {len(dexes)} DEX)\n"
    )
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
