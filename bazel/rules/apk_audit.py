#!/usr/bin/env python3
"""Generic invariant-driven Android APK and App Bundle (.aab) contract auditor.

Audits universal APK/AAB invariants (16 KB ELF64 PT_LOAD alignment, signing/validation,
build-derived native libs, stored asset trees, required non-empty entries, and optional ART
baseline profiles from ApkPackInfo).
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import subprocess
import sys
import zipfile

from bazel.rules.elf_audit import verify_16kb_alignment_bytes

# Android ServiceInfo.FOREGROUND_SERVICE_TYPE_* bitmask values and required permissions.
_FGS_TYPE_BITS: dict[str, int] = {
    "dataSync": 1 << 0,
    "mediaPlayback": 1 << 1,
    "phoneCall": 1 << 2,
    "location": 1 << 3,
    "connectedDevice": 1 << 4,
    "mediaProjection": 1 << 5,
    "camera": 1 << 6,
    "microphone": 1 << 7,
    "health": 1 << 8,
    "remoteMessaging": 1 << 9,
    "systemExempted": 1 << 10,
    "shortService": 1 << 11,
    "mediaProcessing": 1 << 13,
    "specialUse": 1 << 30,
}

_FGS_REQUIRED_PERMISSIONS: dict[str, tuple[str, ...]] = {
    "camera": ("android.permission.FOREGROUND_SERVICE_CAMERA", "android.permission.CAMERA"),
    "connectedDevice": ("android.permission.FOREGROUND_SERVICE_CONNECTED_DEVICE",),
    "dataSync": ("android.permission.FOREGROUND_SERVICE_DATA_SYNC",),
    "health": ("android.permission.FOREGROUND_SERVICE_HEALTH",),
    "location": ("android.permission.FOREGROUND_SERVICE_LOCATION",),
    "mediaPlayback": ("android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK",),
    "mediaProcessing": ("android.permission.FOREGROUND_SERVICE_MEDIA_PROCESSING",),
    "mediaProjection": ("android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION",),
    "microphone": (
        "android.permission.FOREGROUND_SERVICE_MICROPHONE",
        "android.permission.RECORD_AUDIO",
    ),
    "phoneCall": ("android.permission.FOREGROUND_SERVICE_PHONE_CALL",),
    "remoteMessaging": ("android.permission.FOREGROUND_SERVICE_REMOTE_MESSAGING",),
    "specialUse": ("android.permission.FOREGROUND_SERVICE_SPECIAL_USE",),
    "systemExempted": ("android.permission.FOREGROUND_SERVICE_SYSTEM_EXEMPTED",),
}


def check_service_fgs_types(xml: str, specs: list[str]) -> None:
    """Verifies merged APK manifest foregroundServiceType bitmasks and matching permissions."""
    if not specs:
        return
    services: dict[str, int] = {}
    in_service = False
    cur_name: str | None = None
    cur_fgs_type: int = 0
    attr_name_re = re.compile(
        r"^A:\s+(?:http://schemas\.android\.com/apk/res/)?android:name\([^)]*\)=\"([^\"]+)\""
    )
    attr_fgs_re = re.compile(
        r"^A:\s+(?:http://schemas\.android\.com/apk/res/)?android:foregroundServiceType\([^)]*\)"
        r"=(?:\([^)]*\))?(0x[0-9a-fA-F]+|\d+)"
    )

    def flush() -> None:
        if cur_name is not None:
            services[cur_name] = cur_fgs_type

    for raw_line in xml.splitlines():
        stripped = raw_line.lstrip(" ")
        if stripped.startswith("E: "):
            if in_service:
                flush()
                in_service = False
                cur_name = None
                cur_fgs_type = 0
            if stripped.startswith("E: service "):
                in_service = True
                cur_name = None
                cur_fgs_type = 0
        elif in_service:
            name_m = attr_name_re.match(stripped)
            if name_m:
                cur_name = name_m.group(1)
                continue
            fgs_m = attr_fgs_re.match(stripped)
            if fgs_m:
                cur_fgs_type = int(fgs_m.group(1), 0)
    if in_service:
        flush()

    for spec in specs:
        service, types_str = spec.split("=", 1)
        expected_types = [t for t in types_str.split("|") if t]
        expected_mask = 0
        for fgs_type in expected_types:
            if fgs_type not in _FGS_TYPE_BITS:
                sys.exit(f"Unknown foregroundServiceType token in audit spec: {fgs_type!r}")
            expected_mask |= _FGS_TYPE_BITS[fgs_type]
            for perm in _FGS_REQUIRED_PERMISSIONS.get(fgs_type, ()):
                if f'"{perm}"' not in xml:
                    sys.exit(
                        f"Service {service} declares foregroundServiceType={fgs_type} "
                        f"without required permission {perm}"
                    )
        if service not in services:
            sys.exit(
                f"Expected foreground service not found in AndroidManifest.xml: {service} "
                f"(found {len(services)} services, e.g. {sorted(services)[:5]})"
            )
        actual_mask = services[service]
        if actual_mask != expected_mask:
            sys.exit(
                f"Service {service} foregroundServiceType mismatch: "
                f"got 0x{actual_mask:x}, expected 0x{expected_mask:x} ({types_str})"
            )


def check_elf_16k(name: str, data: bytes) -> None:
    try:
        verify_16kb_alignment_bytes(name, data)
    except ValueError as exc:
        sys.exit(str(exc))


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
    check_service_fgs_types(xml, args.expected_service_fgs_types)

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
    p_apk.add_argument("--expected-service-fgs-types", action="append", default=[])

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
