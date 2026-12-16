#!/usr/bin/env python3
"""Generic invariant-driven Android APK and App Bundle (.aab) contract auditor.

Audits universal APK/AAB invariants (16 KB ELF64 PT_LOAD alignment, signing/validation,
build-derived native libs, stored asset trees, required non-empty entries, and optional ART
baseline profiles from ApkPackInfo).
"""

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
        p_type, _, p_offset, p_vaddr, _, _, _, p_align = struct.unpack_from(
            "<IIQQQQQQ", data, e_phoff + i * e_phentsize
        )
        if p_type == 1:
            loads += 1
            if p_align < 0x4000 or (p_align % 0x4000) != 0:
                sys.exit(f"{name}: PT_LOAD p_align 0x{p_align:x} < 0x4000 or not 16 KB aligned")
            if (p_offset % 0x4000) != (p_vaddr % 0x4000):
                sys.exit(
                    f"{name}: PT_LOAD #{loads} violates 16 KB congruence: "
                    f"p_offset=0x{p_offset:x}, p_vaddr=0x{p_vaddr:x}"
                )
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


def check_erofs_16k(zf: zipfile.ZipFile, entry: str) -> None:
    with zf.open(entry) as fh:
        hdr = fh.read(1040)
    if len(hdr) < 1040:
        sys.exit(f"{entry}: truncated EROFS image ({len(hdr)} bytes)")
    magic = struct.unpack_from("<I", hdr, 1024)[0]
    if magic != 0xE0F5E1E2:
        sys.exit(f"{entry}: invalid EROFS magic 0x{magic:x} (want 0xe0f5e1e2)")
    blkszbits = hdr[1024 + 12]
    if blkszbits != 14:
        sys.exit(f"{entry}: EROFS blkszbits={blkszbits}, want 14 (16 KiB)")


def check_forbidden_asset_prefixes(
    infos: dict[str, zipfile.ZipInfo],
    root_prefix: str,
    forbidden: list[str],
) -> None:
    for prefix in forbidden:
        norm = prefix.lstrip("/")
        full = f"{root_prefix}{norm}"
        hits = sorted(k for k in infos if k.startswith(full))
        if hits:
            sys.exit(f"Forbidden asset prefix {full} matched {len(hits)} entries (e.g. {hits[0]})")


def check_baseline_profile(
    zf: zipfile.ZipFile,
    infos: dict[str, zipfile.ZipInfo],
    prefix: str,
    *,
    require_stored: bool,
) -> None:
    for name, magic in (("baseline.prof", b"pro\x00"), ("baseline.profm", b"prm\x00")):
        rel = f"{prefix}/{name}"
        if rel not in infos:
            sys.exit(f"Missing ART baseline profile entry: {rel}")
        if require_stored and infos[rel].compress_type != zipfile.ZIP_STORED:
            sys.exit(f"ART profile must be ZIP_STORED: {rel}")
        data = zf.read(rel)
        if len(data) <= 8 or data[:4] != magic:
            sys.exit(f"Invalid ART profile header in {rel}: {data[:4]!r}")


def audit_apk(
    args: argparse.Namespace,
    expected_stored_assets: list[str],
    expected_compressed_assets: list[str],
) -> str:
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

        for asset in expected_stored_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared stored asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Asset is compressed (must be ZIP_STORED): {asset}")
            if asset.endswith(".erofs"):
                check_erofs_16k(zf, asset)

        for asset in expected_compressed_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared compressed asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_DEFLATED:
                sys.exit(f"Asset is not compressed (must be ZIP_DEFLATED): {asset}")

        check_forbidden_asset_prefixes(infos, "assets/", args.forbidden_asset_prefix)

        for entry in args.required_nonempty_entry:
            if entry not in infos:
                sys.exit(f"Missing required entry: {entry}")
            if not zf.read(entry).strip():
                sys.exit(f"Required entry is empty: {entry}")

        if args.require_baseline_profile:
            check_baseline_profile(zf, infos, "assets/dexopt", require_stored=True)

    return (
        f"OK: audited {args.apk} ({len(all_sos)} 16KB .so, "
        f"{len(expected_stored_assets)} stored assets, "
        f"{len(expected_compressed_assets)} compressed assets, {len(dexes)} stored DEX)\n"
    )


def audit_aab(args: argparse.Namespace, expected_assets: list[str]) -> str:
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

    with zipfile.ZipFile(args.aab, "r") as zf:
        infos = {i.filename: i for i in zf.infolist()}
        for req in ("BundleConfig.pb", "base/manifest/AndroidManifest.xml", "base/resources.pb"):
            if req not in infos:
                sys.exit(f"AAB missing required entry: {req}")

        dexes = sorted(k for k in infos if k.startswith("base/dex/classes") and k.endswith(".dex"))
        if not dexes:
            sys.exit("AAB contains no base/dex/classes*.dex")

        all_sos = sorted(k for k in infos if k.startswith("base/lib/") and k.endswith(".so"))
        for so in args.expected_so:
            aab_so = f"base/{so}"
            if aab_so not in infos:
                sys.exit(f"AAB missing build-declared native library: {aab_so}")
        for so in all_sos:
            check_elf_16k(so, zf.read(so))

        for asset in expected_assets:
            aab_asset = f"base/{asset}"
            if aab_asset not in infos:
                sys.exit(f"AAB missing build-declared asset: {aab_asset}")
            if asset.endswith(".erofs"):
                check_erofs_16k(zf, aab_asset)

        check_forbidden_asset_prefixes(infos, "base/assets/", args.forbidden_asset_prefix)

        for entry in args.required_nonempty_entry:
            aab_entry = entry if entry.startswith("base/") else f"base/root/{entry}"
            if aab_entry not in infos:
                sys.exit(f"AAB missing required entry: {aab_entry}")
            if not zf.read(aab_entry).strip():
                sys.exit(f"AAB required entry is empty: {aab_entry}")

        if args.require_baseline_profile:
            check_baseline_profile(
                zf,
                infos,
                "BUNDLE-METADATA/com.android.tools.build.profiles",
                require_stored=False,
            )

    return (
        f"OK: audited {args.aab} ({len(all_sos)} 16KB .so, "
        f"{len(expected_assets)} build-derived assets, {len(dexes)} DEX)\n"
    )


def main() -> int:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--expected-so", action="append", default=[])
    common.add_argument("--expected-stored-asset", action="append", default=[])
    common.add_argument("--expected-compressed-asset", action="append", default=[])
    common.add_argument("--expected-stored-asset-dir", action="append", default=[])
    common.add_argument("--forbidden-asset-prefix", action="append", default=[])
    common.add_argument("--required-nonempty-entry", action="append", default=[])
    common.add_argument("--require-baseline-profile", action="store_true")
    common.add_argument("--out-report", default="")

    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="format", required=True)

    p_apk = sub.add_parser("apk", parents=[common])
    p_apk.add_argument("--apk", required=True)
    p_apk.add_argument("--zipalign", required=True)
    p_apk.add_argument("--apksigner", required=True)
    p_apk.add_argument("--aapt2", required=True)
    p_apk.add_argument("--min-process-prefix", action="append", default=[])

    p_aab = sub.add_parser("aab", parents=[common])
    p_aab.add_argument("--aab", required=True)
    p_aab.add_argument("--bundletool", required=True)
    p_aab.add_argument("--jarsigner", default="")

    args = p.parse_args()
    expected_stored_assets = list(args.expected_stored_asset) + collect_expected_dir_assets(
        args.expected_stored_asset_dir
    )
    expected_compressed_assets = list(args.expected_compressed_asset)
    summary = (
        audit_apk(args, expected_stored_assets, expected_compressed_assets)
        if args.format == "apk"
        else audit_aab(args, expected_stored_assets + expected_compressed_assets)
    )
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
