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

from compression import zstd as py_zstd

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


def check_elf_16k(name: str, data: bytes) -> None:
    try:
        verify_16kb_alignment_bytes(name, data)
    except ValueError as exc:
        sys.exit(str(exc))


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


_SEEKABLE_SKIPPABLE_MAGIC = 0x184D2A5E
_SEEKABLE_FOOTER_MAGIC = 0x8F92EAB1
_SEEKABLE_FOOTER_LEN = 9
_SEEKABLE_MIN_LEN = 8 + _SEEKABLE_FOOTER_LEN


def check_erofs_16k_header(entry: str, hdr: bytes) -> None:
    if len(hdr) < 1040:
        sys.exit(f"{entry}: truncated EROFS image ({len(hdr)} bytes)")
    magic = struct.unpack_from("<I", hdr, 1024)[0]
    if magic != 0xE0F5E1E2:
        sys.exit(f"{entry}: invalid EROFS magic 0x{magic:x} (want 0xe0f5e1e2)")
    blkszbits = hdr[1024 + 12]
    if blkszbits != 14:
        sys.exit(f"{entry}: EROFS blkszbits={blkszbits}, want 14 (16 KiB)")


def check_erofs_16k(zf: zipfile.ZipFile, entry: str) -> None:
    with zf.open(entry) as fh:
        hdr = fh.read(1040)
    check_erofs_16k_header(entry, hdr)


def check_zstd_stream_magic(zf: zipfile.ZipFile, entry: str) -> None:
    with zf.open(entry) as fh:
        magic = fh.read(4)
    if magic != b"\x28\xb5\x2f\xfd":
        sys.exit(f"{entry}: invalid zstd frame magic {magic!r} (want b'(\\xb5/\\xfd')")


def check_zstd_asset(zf: zipfile.ZipFile, entry: str) -> None:
    if entry.endswith(".tar.zst"):
        check_zstd_stream_magic(zf, entry)
    else:
        check_zstd_seekable(zf, entry, expect_erofs_16k=entry.endswith(".erofs.zst"))


def check_zstd_seekable(
    zf: zipfile.ZipFile,
    entry: str,
    *,
    expect_erofs_16k: bool = False,
) -> None:
    data = zf.read(entry)
    if len(data) < _SEEKABLE_MIN_LEN:
        sys.exit(f"{entry}: truncated seekable zstd archive ({len(data)} bytes)")
    num_frames, descriptor, footer_magic = struct.unpack_from(
        "<IBI", data, len(data) - _SEEKABLE_FOOTER_LEN
    )
    if footer_magic != _SEEKABLE_FOOTER_MAGIC:
        sys.exit(
            f"{entry}: invalid seekable zstd footer magic 0x{footer_magic:08x} "
            f"(want 0x{_SEEKABLE_FOOTER_MAGIC:08x})"
        )
    if descriptor & 0x7C:
        sys.exit(f"{entry}: non-zero reserved bits in seekable descriptor 0x{descriptor:02x}")
    entry_size = 12 if (descriptor & 0x80) else 8
    payload_size = num_frames * entry_size + _SEEKABLE_FOOTER_LEN
    skippable_total = 8 + payload_size
    if skippable_total > len(data):
        sys.exit(f"{entry}: seek table ({skippable_total} B) exceeds archive ({len(data)} B)")
    skip_off = len(data) - skippable_total
    skip_magic, hdr_size = struct.unpack_from("<II", data, skip_off)
    if skip_magic != _SEEKABLE_SKIPPABLE_MAGIC:
        sys.exit(
            f"{entry}: invalid seek table skippable magic 0x{skip_magic:08x} "
            f"(want 0x{_SEEKABLE_SKIPPABLE_MAGIC:08x})"
        )
    if hdr_size != payload_size:
        sys.exit(f"{entry}: seek table size mismatch (header={hdr_size}, expected={payload_size})")

    comp_sum = 0
    first_comp = 0
    first_decomp = 0
    cursor = skip_off + 8
    for idx in range(num_frames):
        comp_size, decomp_size = struct.unpack_from("<II", data, cursor)
        cursor += entry_size
        if comp_size == 0:
            sys.exit(f"{entry}: seek table frame {idx} has zero compressed size")
        if idx == 0:
            first_comp = comp_size
            first_decomp = decomp_size
        comp_sum += comp_size
    if comp_sum != skip_off:
        sys.exit(
            f"{entry}: compressed frame sum ({comp_sum}) does not match data section ({skip_off})"
        )

    if expect_erofs_16k:
        if num_frames == 0:
            sys.exit(f"{entry}: empty seekable zstd archive cannot contain an EROFS image")
        first_frame = py_zstd.decompress(data[:first_comp])
        if len(first_frame) != first_decomp:
            sys.exit(
                f"{entry}: frame 0 decompressed size {len(first_frame)} != table {first_decomp}"
            )
        check_erofs_16k_header(entry, first_frame)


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
            if infos[so].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Native library is compressed (must be ZIP_STORED): {so}")
            check_elf_16k(so, zf.read(so))

        for asset in expected_stored_assets:
            if asset not in infos:
                sys.exit(f"Missing build-declared stored asset: {asset}")
            if infos[asset].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"Asset is compressed (must be ZIP_STORED): {asset}")

        # Audit EVERY .erofs and seekable .zst asset anywhere in the APK.
        all_erofs = sorted(k for k in infos if k.startswith("assets/") and k.endswith(".erofs"))
        for erofs in all_erofs:
            if infos[erofs].compress_type != zipfile.ZIP_STORED:
                sys.exit(f"EROFS asset is compressed (must be ZIP_STORED): {erofs}")
            check_erofs_16k(zf, erofs)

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
            if not zf.read(entry).strip():
                sys.exit(f"Required entry is empty: {entry}")

        if args.require_baseline_profile:
            check_baseline_profile(zf, infos, "assets/dexopt", require_stored=True)

    if args.base_apk_no_class_overlap and dexes:
        split_classes = collect_apk_dex_classes(args.apk)
        base_classes = collect_apk_dex_classes(args.base_apk_no_class_overlap)
        overlap = sorted(split_classes & base_classes)
        if overlap:
            sample = ", ".join(overlap[:10])
            sys.exit(
                f"Feature split DEX has {len(overlap)} class(es) overlapping with base APK "
                f"{args.base_apk_no_class_overlap}: {sample}"
            )

    split_tag = f", split={args.expected_split_name}" if args.expected_split_name else ""
    return (
        f"OK: audited {args.apk} ({len(all_sos)} 16KB .so, "
        f"{len(expected_stored_assets)} stored assets, "
        f"{len(expected_compressed_assets)} compressed assets, "
        f"{len(dexes)} stored DEX{split_tag})\n"
    )


def add_common_audit_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--expected-so", action="append", default=[])
    parser.add_argument("--expected-stored-asset", action="append", default=[])
    parser.add_argument("--expected-compressed-asset", action="append", default=[])
    parser.add_argument("--expected-stored-asset-dir", action="append", default=[])
    parser.add_argument("--forbidden-asset-prefix", action="append", default=[])
    parser.add_argument("--required-nonempty-entry", action="append", default=[])
    parser.add_argument("--require-baseline-profile", action="store_true")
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
    summary = audit_apk(args, expected_stored, list(args.expected_compressed_asset))
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
