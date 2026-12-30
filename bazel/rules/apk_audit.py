#!/usr/bin/env python3
"""Generic invariant-driven Android APK, Feature Split APK, and App Bundle (.aab) contract auditor.

Audits universal APK/AAB invariants (16 KB ELF64 PT_LOAD alignment, signing/validation,
build-derived native libs, stored/compressed asset trees, required non-empty entries,
optional ART baseline profiles, feature split manifest & DEX class disjointness, and
per-module AAB + `bundletool build-apks` output verification).
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import subprocess
import sys
import zipfile

from bazel.rules.elf_audit import (
    ELF_PAGE_SIZE,
    parse_erofs_elf_header_stream,
    verify_16kb_alignment_stream,
)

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

_SPLIT_ATTR_RE = re.compile(r'^A:\s+split="([^"]+)"')
_IS_FEATURE_SPLIT_RE = re.compile(
    r"^A:\s+(?:http://schemas\.android\.com/apk/res/)?android:isFeatureSplit\([^)]*\)"
    r"=(?:\([^)]*\))?(true|0xffffffff|-1|0x1|1)\b",
    re.IGNORECASE,
)
_HAS_CODE_FALSE_RE = re.compile(
    r"^A:\s+(?:http://schemas\.android\.com/apk/res/)?android:hasCode\([^)]*\)"
    r"=(?:\([^)]*\))?(false|0x0|0)\b",
    re.IGNORECASE,
)
_DEBUGGABLE_ATTR_RE = re.compile(
    r"^A:\s+(?:http://schemas\.android\.com/apk/res/)?android:debuggable\([^)]*\)"
    r"=(?:\([^)]*\))?(\S+)",
    re.IGNORECASE,
)
_BOOL_TRUE_TOKENS = frozenset({"true", "0xffffffff", "-1", "0x1", "1"})
_BOOL_FALSE_TOKENS = frozenset({"false", "0x0", "0"})


def parse_application_debuggable(xml: str) -> bool | None:
    """Extracts android:debuggable on <application> from aapt2 xmltree output."""
    in_application = False
    for raw_line in xml.splitlines():
        stripped = raw_line.lstrip(" ")
        if stripped.startswith("E: "):
            in_application = stripped.startswith("E: application ")
            continue
        if not in_application:
            continue
        match = _DEBUGGABLE_ATTR_RE.match(stripped)
        if not match:
            continue
        token = match.group(1).lower()
        if token in _BOOL_TRUE_TOKENS:
            return True
        if token in _BOOL_FALSE_TOKENS:
            return False
        raise ValueError(f"Unrecognized android:debuggable attribute value: {stripped!r}")
    return None


def check_forbid_debuggable(xml: str, *, context: str = "") -> None:
    """Fails if <application> sets android:debuggable=\"true\" (or a non-boolean literal)."""
    tag = f"{context}: " if context else ""
    try:
        debuggable = parse_application_debuggable(xml)
    except ValueError as exc:
        sys.exit(f"{tag}{exc}")
    if debuggable is True:
        sys.exit(f'{tag}release artifact must not set android:debuggable="true" on <application>')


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


def check_feature_split_manifest(
    xml: str,
    *,
    expected_split_name: str,
    require_feature_split: bool,
) -> bool:
    """Checks split & isFeatureSplit manifest attributes; returns whether hasCode is false."""
    in_manifest = False
    in_application = False
    actual_split: str | None = None
    is_feature_split = False
    has_code_false = False

    for raw_line in xml.splitlines():
        stripped = raw_line.lstrip(" ")
        if stripped.startswith("E: "):
            in_manifest = stripped.startswith("E: manifest ")
            in_application = stripped.startswith("E: application ")
            continue
        if in_manifest:
            split_m = _SPLIT_ATTR_RE.match(stripped)
            if split_m:
                actual_split = split_m.group(1)
            if _IS_FEATURE_SPLIT_RE.match(stripped):
                is_feature_split = True
        elif in_application and _HAS_CODE_FALSE_RE.match(stripped):
            has_code_false = True

    if require_feature_split and not is_feature_split:
        sys.exit("Feature split APK missing android:isFeatureSplit=true on <manifest>")
    if expected_split_name and actual_split != expected_split_name:
        sys.exit(
            f"Feature split name mismatch: got {actual_split!r}, expected {expected_split_name!r}"
        )
    return has_code_false


def _read_uleb128(data: bytes, offset: int) -> tuple[int, int]:
    result = 0
    shift = 0
    while True:
        if offset >= len(data):
            raise ValueError("truncated ULEB128 in DEX string_data_item")
        byte = data[offset]
        offset += 1
        result |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            return result, offset
        shift += 7
        if shift > 35:
            raise ValueError("invalid ULEB128 in DEX string_data_item")


def _extract_dex_class_descriptors(dex_bytes: bytes, source: str) -> set[str]:
    if len(dex_bytes) < 112 or dex_bytes[:4] != b"dex\n":
        sys.exit(f"{source}: invalid DEX header")
    string_ids_size, string_ids_off = struct.unpack_from("<II", dex_bytes, 56)
    type_ids_size, type_ids_off = struct.unpack_from("<II", dex_bytes, 64)
    class_defs_size, class_defs_off = struct.unpack_from("<II", dex_bytes, 96)
    classes: set[str] = set()
    for idx in range(class_defs_size):
        class_idx = struct.unpack_from("<I", dex_bytes, class_defs_off + idx * 32)[0]
        if class_idx >= type_ids_size:
            sys.exit(f"{source}: class_idx {class_idx} out of range ({type_ids_size})")
        desc_idx = struct.unpack_from("<I", dex_bytes, type_ids_off + class_idx * 4)[0]
        if desc_idx >= string_ids_size:
            sys.exit(f"{source}: descriptor_idx {desc_idx} out of range ({string_ids_size})")
        str_data_off = struct.unpack_from("<I", dex_bytes, string_ids_off + desc_idx * 4)[0]
        _, start = _read_uleb128(dex_bytes, str_data_off)
        end = dex_bytes.index(b"\x00", start)
        classes.add(dex_bytes[start:end].decode("utf-8", errors="replace"))
    return classes


def collect_apk_dex_classes(apk_path: str) -> set[str]:
    classes: set[str] = set()
    with zipfile.ZipFile(apk_path, "r") as zf:
        for info in zf.infolist():
            if info.filename.startswith("classes") and info.filename.endswith(".dex"):
                classes |= _extract_dex_class_descriptors(
                    zf.read(info.filename), f"{apk_path}:{info.filename}"
                )
    return classes


def zip_entry_data_offset(apk_path: str, info: zipfile.ZipInfo) -> int:
    with open(apk_path, "rb") as fh:
        fh.seek(info.header_offset)
        local_hdr = fh.read(30)
    if len(local_hdr) < 30 or local_hdr[:4] != b"PK\x03\x04":
        sys.exit(f"{apk_path}: invalid ZIP local file header for {info.filename}")
    fname_len, extra_len = struct.unpack_from("<HH", local_hdr, 26)
    return int(info.header_offset) + 30 + int(fname_len) + int(extra_len)


def check_elf_16k(
    zf: zipfile.ZipFile,
    entry: str,
    file_size: int,
    *,
    erofs_lib_prefix: str = "",
    erofs_note_name: str = "",
    erofs_note_type: str = "",
    erofs_note_version: int = 1,
    display_name: str = "",
) -> None:
    label = display_name or entry
    try:
        with zf.open(entry) as fh:
            if erofs_lib_prefix and os.path.basename(entry).startswith(erofs_lib_prefix):
                if not erofs_note_name or not erofs_note_type:
                    raise ValueError(
                        f"{label}: --erofs-note-name and --erofs-note-type are required "
                        f"for EROFS library prefix {erofs_lib_prefix!r}"
                    )
                parse_erofs_elf_header_stream(
                    label,
                    fh,
                    file_size,
                    note_name=erofs_note_name.encode("ascii") + b"\x00",
                    note_type=int(erofs_note_type, 0),
                    note_version=erofs_note_version,
                )
            else:
                verify_16kb_alignment_stream(label, fh)
    except ValueError as exc:
        sys.exit(str(exc))


def check_no_raw_erofs_assets(
    infos: dict[str, zipfile.ZipInfo],
    prefix: str,
    *,
    erofs_lib_prefix: str = "",
    context: str = "",
) -> None:
    hits = sorted(k for k in infos if k.startswith(prefix) and k.endswith(".erofs"))
    if hits:
        tag = f"{context}: " if context else ""
        wrap_hint = f"{erofs_lib_prefix}<name>.so" if erofs_lib_prefix else "<prefix><name>.so"
        sys.exit(
            f"{tag}forbidden raw .erofs asset(s) present under {prefix} "
            f"(must be wrapped as lib/<abi>/{wrap_hint}): {hits[:5]}"
        )


def collect_expected_dir_assets(specs: list[str]) -> list[str]:
    expected: list[str] = []
    for spec in specs:
        prefix, root = spec.split("=", 1)
        norm_prefix = prefix.strip("/")
        for dirpath, _, filenames in os.walk(root):
            for fname in sorted(filenames):
                rel = os.path.relpath(os.path.join(dirpath, fname), root).replace("\\", "/")
                apk_rel = f"assets/{norm_prefix}/{rel}" if norm_prefix else f"assets/{rel}"
                expected.append(apk_rel)
    return expected


def check_zstd_stream_magic(zf: zipfile.ZipFile, entry: str) -> None:
    with zf.open(entry) as fh:
        magic = fh.read(4)
    if magic != b"\x28\xb5\x2f\xfd":
        sys.exit(f"{entry}: invalid zstd frame magic {magic!r} (want b'(\\xb5/\\xfd')")


def check_zstd_asset(zf: zipfile.ZipFile, entry: str) -> None:
    if not entry.endswith(".tar.zst"):
        sys.exit(f"{entry}: unsupported .zst asset (only .tar.zst bundles are permitted)")
    check_zstd_stream_magic(zf, entry)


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
    debuggable = parse_application_debuggable(xml)
    if args.forbid_debuggable:
        check_forbid_debuggable(xml, context=args.apk)

    is_split = bool(args.require_feature_split or args.expected_split_name)
    has_code_false = check_feature_split_manifest(
        xml,
        expected_split_name=args.expected_split_name,
        require_feature_split=is_split,
    )

    with zipfile.ZipFile(args.apk, "r") as zf:
        infos = {i.filename: i for i in zf.infolist()}

        dexes = sorted(k for k in infos if k.startswith("classes") and k.endswith(".dex"))
        if not dexes and not (is_split and has_code_false):
            sys.exit("APK contains no classes*.dex")
        for d in dexes:
            if infos[d].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"DEX entry is compressed (must be ZIP_STORED): {d}")

        if is_split:
            meta_services = sorted(k for k in infos if k.startswith("META-INF/services/"))
            if meta_services:
                sys.exit(
                    "Feature split APK must not contain root META-INF/services/ entries "
                    f"(found {meta_services[0]})"
                )

        # Audit ALL native libraries present in the APK (no stale hardcoded allowlist).
        all_sos = sorted(k for k in infos if k.startswith("lib/") and k.endswith(".so"))
        for so in args.expected_so:
            if so not in infos:
                sys.exit(f"Missing build-declared native library: {so}")
        for so in all_sos:
            info = infos[so]
            if info.compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Native library is compressed (must be ZIP_STORED): {so}")
            offset = zip_entry_data_offset(args.apk, info)
            if (offset % ELF_PAGE_SIZE) != 0:
                sys.exit(f"{so}: ZIP data offset 0x{offset:x} is not 16 KB aligned")
            check_elf_16k(
                zf,
                so,
                info.file_size,
                erofs_lib_prefix=args.erofs_lib_prefix,
                erofs_note_name=args.erofs_note_name,
                erofs_note_type=args.erofs_note_type,
                erofs_note_version=args.erofs_note_version,
            )

        for asset in expected_stored_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared stored asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Asset is compressed (must be ZIP_STORED): {asset}")

        check_no_raw_erofs_assets(infos, "assets/", erofs_lib_prefix=args.erofs_lib_prefix)

        all_zst = sorted(k for k in infos if k.startswith("assets/") and k.endswith(".zst"))
        for zst in all_zst:
            if infos[zst].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Zstd asset is compressed (must be ZIP_STORED): {zst}")
            check_zstd_asset(zf, zst)

        for asset in expected_compressed_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared compressed asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_DEFLATED:
                sys.exit(f"Asset is not compressed (must be ZIP_DEFLATED): {asset}")

        check_forbidden_asset_prefixes(infos, "assets/", args.forbidden_asset_prefix)

        for entry in args.forbidden_entry:
            if entry in infos:
                sys.exit(f"Forbidden entry present in APK: {entry}")

        for entry in args.required_nonempty_entry:
            if entry not in infos:
                sys.exit(f"Missing required entry: {entry}")
            if entry.endswith(".so"):
                if infos[entry].file_size <= 0:
                    sys.exit(f"Required entry is empty: {entry}")
            elif not zf.read(entry).strip():
                sys.exit(f"Required entry is empty: {entry}")

        if args.require_baseline_profile:
            check_baseline_profile(zf, infos, "assets/dexopt", require_stored=True)

    if is_split and (not has_code_false or dexes) and not args.base_apk_no_class_overlap:
        sys.exit(
            "Feature split APK with code (hasCode != false) requires "
            "--base-apk-no-class-overlap to verify DEX class disjointness"
        )

    if args.base_apk_no_class_overlap and dexes:
        split_classes = collect_apk_dex_classes(args.apk)
        base_classes = collect_apk_dex_classes(args.base_apk_no_class_overlap)
        if not base_classes:
            sys.exit(
                f"Base APK {args.base_apk_no_class_overlap} contains no DEX classes "
                "(cannot verify feature split class disjointness)"
            )
        overlap = sorted(split_classes & base_classes)
        if overlap:
            sample = ", ".join(overlap[:10])
            sys.exit(
                f"Feature split DEX has {len(overlap)} class(es) overlapping with base APK "
                f"{args.base_apk_no_class_overlap}: {sample}"
            )

    split_tag = f", split={args.expected_split_name}" if args.expected_split_name else ""
    debuggable_tag = f", debuggable={str(debuggable).lower()}" if debuggable is not None else ""
    return (
        f"OK: audited {args.apk} ({len(all_sos)} 16KB .so, "
        f"{len(expected_stored_assets)} stored assets, "
        f"{len(expected_compressed_assets)} compressed assets, "
        f"{len(dexes)} stored DEX{split_tag}{debuggable_tag})\n"
    )


def add_common_audit_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--expected-so", action="append", default=[])
    parser.add_argument("--expected-stored-asset", action="append", default=[])
    parser.add_argument("--expected-compressed-asset", action="append", default=[])
    parser.add_argument("--expected-stored-asset-dir", action="append", default=[])
    parser.add_argument("--expected-compressed-asset-dir", action="append", default=[])
    parser.add_argument("--forbidden-asset-prefix", action="append", default=[])
    parser.add_argument("--required-nonempty-entry", action="append", default=[])
    parser.add_argument("--require-baseline-profile", action="store_true")
    parser.add_argument("--forbid-debuggable", action="store_true")
    parser.add_argument("--erofs-lib-prefix", default="")
    parser.add_argument("--erofs-note-name", default="")
    parser.add_argument("--erofs-note-type", default="")
    parser.add_argument("--erofs-note-version", type=int, default=1)
    parser.add_argument("--out-report", default="")


def main() -> int:
    p = argparse.ArgumentParser()
    add_common_audit_args(p)
    p.add_argument("--apk", required=True)
    p.add_argument("--zipalign", required=True)
    p.add_argument("--apksigner", required=True)
    p.add_argument("--aapt2", required=True)
    p.add_argument("--min-process-prefix", action="append", default=[])
    p.add_argument("--expected-service-fgs-types", action="append", default=[])
    p.add_argument("--expected-split-name", default="")
    p.add_argument("--require-feature-split", action="store_true")
    p.add_argument("--base-apk-no-class-overlap", default="")
    p.add_argument("--forbidden-entry", action="append", default=[])

    args = p.parse_args()
    expected_stored = list(args.expected_stored_asset) + collect_expected_dir_assets(
        args.expected_stored_asset_dir
    )
    expected_compressed = list(args.expected_compressed_asset) + collect_expected_dir_assets(
        args.expected_compressed_asset_dir
    )
    summary = audit_apk(args, expected_stored, expected_compressed)
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
