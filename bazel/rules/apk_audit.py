#!/usr/bin/env python3
"""Generic invariant-driven APK contract auditor.

Audits universal APK invariants (16 KB zipalign, v3 signature, all lib/*/*.so ELF64 16 KB
PT_LOAD + ZIP_STORED, all classes*.dex ZIP_STORED, zero unexpanded ${applicationId}) plus
build-derived native libs, stored asset trees, and optional ART baseline profiles from ApkPackInfo.
"""

import argparse
import os
import struct
import subprocess
import sys
import tempfile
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
    p.add_argument("--apk", required=True)
    p.add_argument("--zipalign", required=True)
    p.add_argument("--apksigner", required=True)
    p.add_argument("--aapt2", required=True)
    p.add_argument("--llvm-nm", default="")
    p.add_argument("--expected-so", action="append", default=[])
    p.add_argument("--expected-stored-asset", action="append", default=[])
    p.add_argument("--expected-stored-asset-dir", action="append", default=[])
    p.add_argument("--required-nonempty-entry", action="append", default=[])
    p.add_argument("--min-process-prefix", action="append", default=[])
    p.add_argument("--unique-symbol-owner", action="append", default=[])
    p.add_argument("--require-baseline-profile", action="store_true")
    p.add_argument("--out-report", default="")
    args = p.parse_args()

    subprocess.run([args.zipalign, "-c", "-P", "16", "4", args.apk], check=True)

    sig = subprocess.run(
        [args.apksigner, "verify", "--verbose", args.apk],
        capture_output=True,
        text=True,
        check=True,
    )
    # On minSdk >= 28, apksigner verify validates APK Signature Scheme v3 (which supersedes v2).
    if "Verified using v3 scheme (APK Signature Scheme v3): true" not in sig.stdout:
        sys.exit(f"APK missing v3 signature:\n{sig.stdout}")

    xml = subprocess.check_output(
        [args.aapt2, "dump", "xmltree", "--file", "AndroidManifest.xml", args.apk],
        text=True,
    )
    if "${applicationId}" in xml:
        sys.exit("Unexpanded ${applicationId} placeholder found in AndroidManifest.xml")
    if (
        "android:foregroundServiceType" in xml
        and '"android.permission.FOREGROUND_SERVICE"' not in xml
    ):
        sys.exit(
            "AndroidManifest.xml declares android:foregroundServiceType without "
            "android.permission.FOREGROUND_SERVICE"
        )
    for spec in args.min_process_prefix:
        prefix, min_str = spec.split("=", 1)
        min_count = int(min_str)
        token = f'"{prefix}'
        count = sum(1 for ln in xml.splitlines() if token in ln and "android:process" in ln)
        if count < min_count:
            sys.exit(f"Expected >= {min_count} services with process prefix {prefix}, got {count}")

    expected_stored_assets = list(args.expected_stored_asset) + collect_expected_dir_assets(
        args.expected_stored_asset_dir
    )

    with zipfile.ZipFile(args.apk, "r") as zf:
        infos = {i.filename: i for i in zf.infolist()}

        dexes = [k for k in infos if k.startswith("classes") and k.endswith(".dex")]
        if not dexes:
            sys.exit("APK contains no classes*.dex")
        for d in dexes:
            if infos[d].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"DEX entry is compressed (must be ZIP_STORED): {d}")

        # Audit ALL native libraries present in the APK (no stale hardcoded allowlist).
        all_sos = sorted(k for k in infos if k.startswith("lib/") and k.endswith(".so"))
        for so in args.expected_so:
            if so not in infos:
                sys.exit(f"Missing build-declared native library: {so}")
        for so in all_sos:
            if infos[so].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Native library is compressed (must be ZIP_STORED): {so}")
            check_elf_16k(so, zf.read(so))

        if args.unique_symbol_owner:
            if not args.llvm_nm:
                sys.exit("--unique-symbol-owner requires --llvm-nm")
            owner_by_symbol: dict[str, str] = {}
            for spec in args.unique_symbol_owner:
                owner, sym = spec.split("=", 1)
                owner_by_symbol[sym] = owner
            seen_owners: dict[str, set[str]] = {}
            with tempfile.TemporaryDirectory() as tmpdir:
                for so in all_sos:
                    base = os.path.basename(so)
                    so_path = os.path.join(tmpdir, base)
                    with open(so_path, "wb") as out_f:
                        out_f.write(zf.read(so))
                    nm_out = subprocess.check_output(
                        [args.llvm_nm, "-D", "--defined-only", "--format=posix", so_path],
                        text=True,
                    )
                    defined = {
                        ln.split()[0].split("@", 1)[0]
                        for ln in nm_out.splitlines()
                        if ln.strip()
                    }
                    for sym, expected_owner in owner_by_symbol.items():
                        if sym not in defined:
                            continue
                        if base != expected_owner:
                            sys.exit(
                                f"Duplicate native library symbol {sym}: exported by {so} "
                                f"(must only be exported by {expected_owner})"
                            )
                        seen_owners.setdefault(expected_owner, set()).add(sym)
            for sym, expected_owner in owner_by_symbol.items():
                if sym not in seen_owners.get(expected_owner, set()):
                    sys.exit(
                        f"Expected unique symbol {sym} missing from owner library {expected_owner}"
                    )

        for asset in expected_stored_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared stored asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Asset is compressed (must be ZIP_STORED): {asset}")

        for entry in args.required_nonempty_entry:
            if entry not in infos:
                sys.exit(f"Missing required entry: {entry}")
            if not zf.read(entry).strip():
                sys.exit(f"Required entry is empty: {entry}")

        if args.require_baseline_profile:
            for rel, magic in (
                ("assets/dexopt/baseline.prof", b"pro\x00"),
                ("assets/dexopt/baseline.profm", b"prm\x00"),
            ):
                if rel not in infos:
                    sys.exit(f"Missing ART baseline profile entry: {rel}")
                if infos[rel].compress_type != zipfile.ZIP_STORED:
                    sys.exit(f"ART profile must be ZIP_STORED: {rel}")
                data = zf.read(rel)
                if len(data) <= 8 or data[:4] != magic:
                    sys.exit(f"Invalid ART profile header in {rel}: {data[:4]!r}")

    summary = (
        f"OK: audited {args.apk} ({len(all_sos)} 16KB .so, "
        f"{len(expected_stored_assets)} build-derived stored assets, {len(dexes)} stored DEX)\n"
    )
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
