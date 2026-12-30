#!/usr/bin/env python3
"""Generic invariant-driven Android App Bundle (.aab) contract auditor."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile

from bazel.rules.apk_audit import (
    add_common_audit_args,
    check_baseline_profile,
    check_elf_16k,
    check_forbid_debuggable,
    check_forbidden_asset_prefixes,
    check_no_raw_erofs_assets,
    check_zstd_asset,
    collect_expected_dir_assets,
    zip_entry_data_offset,
)
from bazel.rules.elf_audit import ELF_PAGE_SIZE

_ANDROID_DEBUGGABLE_ATTR = "{http://schemas.android.com/apk/res/android}debuggable"


def parse_aab_manifest_debuggable(manifest_xml: str, *, context: str = "") -> bool | None:
    """Returns <application android:debuggable> boolean from bundletool dump manifest XML."""
    tag = f"{context}: " if context else ""
    try:
        root = ET.fromstring(manifest_xml)
    except ET.ParseError as exc:
        sys.exit(f"{tag}failed to parse AAB AndroidManifest.xml: {exc}")
    app = root.find("application")
    if app is None:
        return None
    raw = app.attrib.get(_ANDROID_DEBUGGABLE_ATTR)
    if raw is None:
        return None
    normalized = raw.strip().lower()
    if normalized in ("false", "0", "0x0"):
        return False
    if normalized in ("true", "1", "0x1", "0xffffffff", "-1"):
        return True
    sys.exit(f"{tag}unrecognized android:debuggable={raw!r} on <application>")


def check_aab_manifest_forbid_debuggable(manifest_xml: str, *, context: str = "") -> None:
    """Fails if bundletool dump manifest XML declares android:debuggable != false."""
    tag = f"{context}: " if context else ""
    debuggable = parse_aab_manifest_debuggable(manifest_xml, context=context)
    if debuggable is True:
        sys.exit(f"{tag}release AAB must not set android:debuggable='true' on <application>")


def _split_module_spec(spec: str) -> tuple[str, str]:
    if ":" not in spec:
        sys.exit(f"Invalid module-scoped audit spec (expected <module>:<value>): {spec!r}")
    mod, rest = spec.split(":", 1)
    if not mod or not rest:
        sys.exit(f"Invalid module-scoped audit spec: {spec!r}")
    return mod, rest


def _collect_aab_module_expectations(
    args: argparse.Namespace,
    base_stored_assets: list[str],
    base_compressed_assets: list[str],
) -> tuple[list[str], dict[str, list[str]], dict[str, list[str]], dict[str, list[str]]]:
    expected_modules: list[str] = list(dict.fromkeys(args.expected_module))
    if not expected_modules:
        expected_modules = ["base"]
    elif "base" not in expected_modules:
        expected_modules.insert(0, "base")

    mod_sos: dict[str, list[str]] = {m: [] for m in expected_modules}
    mod_stored: dict[str, list[str]] = {m: [] for m in expected_modules}
    mod_compressed: dict[str, list[str]] = {m: [] for m in expected_modules}

    mod_sos["base"].extend(args.expected_so)
    mod_stored["base"].extend(base_stored_assets)
    mod_compressed["base"].extend(base_compressed_assets)

    for spec in args.module_expected_so:
        mod, rel = _split_module_spec(spec)
        mod_sos.setdefault(mod, []).append(rel)
    for spec in args.module_expected_stored_asset:
        mod, rel = _split_module_spec(spec)
        mod_stored.setdefault(mod, []).append(rel)
    for spec in args.module_expected_compressed_asset:
        mod, rel = _split_module_spec(spec)
        mod_compressed.setdefault(mod, []).append(rel)
    for spec in args.module_expected_stored_asset_dir:
        mod, dir_spec = _split_module_spec(spec)
        mod_stored.setdefault(mod, []).extend(collect_expected_dir_assets([dir_spec]))
    for spec in args.module_expected_compressed_asset_dir:
        mod, dir_spec = _split_module_spec(spec)
        mod_compressed.setdefault(mod, []).extend(collect_expected_dir_assets([dir_spec]))

    return expected_modules, mod_sos, mod_stored, mod_compressed


def _verify_bundletool_build_apks(
    args: argparse.Namespace,
    expected_modules: list[str],
    mod_sos: dict[str, list[str]],
    mod_stored: dict[str, list[str]],
) -> int:
    with tempfile.TemporaryDirectory(prefix="aab-build-apks-") as tmp_dir:
        device_spec_path = os.path.join(tmp_dir, "device-spec.json")
        with open(device_spec_path, "w", encoding="utf-8") as fh:
            json.dump(
                {
                    "supportedAbis": ["arm64-v8a"],
                    "supportedLocales": ["en"],
                    "screenDensity": 480,
                    "sdkVersion": 35,
                },
                fh,
            )
        out_dir = os.path.join(tmp_dir, "apks")
        cmd = [
            args.bundletool,
            "build-apks",
            f"--bundle={args.aab}",
            f"--output={out_dir}",
            "--output-format=DIRECTORY",
            f"--device-spec={device_spec_path}",
        ]
        if args.aapt2:
            cmd.append(f"--aapt2={args.aapt2}")
        if args.keystore:
            cmd.extend(
                [
                    f"--ks={args.keystore}",
                    "--ks-pass=pass:android",
                    "--ks-key-alias=androiddebugkey",
                    "--key-pass=pass:android",
                ]
            )
        res = subprocess.run(cmd, check=False, capture_output=True, text=True)
        if res.returncode != 0:
            sys.exit(f"bundletool build-apks failed:\n{res.stdout}\n{res.stderr}")

        apk_paths = [
            os.path.join(dirpath, fname)
            for dirpath, _, filenames in os.walk(out_dir)
            for fname in sorted(filenames)
            if fname.endswith(".apk")
        ]
        if not apk_paths:
            sys.exit(f"bundletool build-apks produced no APKs under {out_dir}")

        all_expected_stored = {asset for assets in mod_stored.values() for asset in assets}
        seen_stored: set[str] = set()
        seen_sos: set[str] = set()
        apk_basenames = [os.path.basename(p) for p in apk_paths]

        for mod in expected_modules:
            if not any(
                name.startswith(f"{mod}-") or name == f"{mod}.apk" for name in apk_basenames
            ):
                sys.exit(
                    f"bundletool build-apks did not emit any split APK for module '{mod}' "
                    f"(got {apk_basenames})"
                )

        for apk_path in apk_paths:
            apk_name = os.path.basename(apk_path)
            if args.forbid_debuggable and args.aapt2:
                xml = subprocess.check_output(
                    [args.aapt2, "dump", "xmltree", "--file", "AndroidManifest.xml", apk_path],
                    text=True,
                )
                check_forbid_debuggable(xml, context=apk_name)
            if args.zipalign:
                za = subprocess.run(
                    [args.zipalign, "-c", "-P", "16", "4", apk_path],
                    check=False,
                    capture_output=True,
                    text=True,
                )
                if za.returncode != 0:
                    sys.exit(
                        f"bundletool-generated split APK failed 16 KB zipalign check ({apk_name}):\n"
                        f"{za.stdout}\n{za.stderr}"
                    )
            with zipfile.ZipFile(apk_path, "r") as apk_zf:
                apk_infos = {i.filename: i for i in apk_zf.infolist()}
                check_no_raw_erofs_assets(
                    apk_infos,
                    "assets/",
                    erofs_lib_prefix=args.erofs_lib_prefix,
                    context=apk_name,
                )
                for info in apk_infos.values():
                    name = info.filename
                    if name.startswith("lib/") and name.endswith(".so"):
                        seen_sos.add(name)
                        if info.compress_type != zipfile.ZIP_STORED:
                            sys.exit(f"{apk_name}:{name}: native lib must be ZIP_STORED")
                        offset = zip_entry_data_offset(apk_path, info)
                        if (offset % ELF_PAGE_SIZE) != 0:
                            sys.exit(
                                f"{apk_name}:{name}: ZIP data offset 0x{offset:x} is not 16 KB aligned"
                            )
                        check_elf_16k(
                            apk_zf,
                            name,
                            info.file_size,
                            erofs_lib_prefix=args.erofs_lib_prefix,
                            erofs_note_name=args.erofs_note_name,
                            erofs_note_type=args.erofs_note_type,
                            erofs_note_version=args.erofs_note_version,
                            display_name=f"{apk_name}:{name}",
                        )
                    elif name.startswith("assets/") and name.endswith(".zst"):
                        if info.compress_type != zipfile.ZIP_STORED:
                            sys.exit(f"{apk_name}:{name}: zstd asset must be ZIP_STORED")
                        check_zstd_asset(apk_zf, name)
                    if name in all_expected_stored:
                        seen_stored.add(name)
                        if info.compress_type != zipfile.ZIP_STORED:
                            sys.exit(
                                f"{apk_name}:{name}: declared stored asset was compressed by bundletool"
                            )

        missing_stored = sorted(all_expected_stored - seen_stored)
        if missing_stored:
            sys.exit(
                f"bundletool build-apks output missing declared stored asset(s): {missing_stored[:5]}"
            )
        all_expected_sos = {so for sos in mod_sos.values() for so in sos}
        missing_sos = sorted(all_expected_sos - seen_sos)
        if missing_sos:
            sys.exit(
                f"bundletool build-apks output missing declared native library(ies): {missing_sos[:5]}"
            )
        return len(apk_paths)


def audit_aab(
    args: argparse.Namespace,
    base_stored_assets: list[str],
    base_compressed_assets: list[str],
) -> str:
    val = subprocess.run(
        [args.bundletool, "validate", f"--bundle={args.aab}"],
        check=False,
        capture_output=True,
        text=True,
    )
    if val.returncode != 0:
        sys.exit(f"bundletool validate failed:\n{val.stdout}\n{val.stderr}")

    dump = subprocess.run(
        [args.bundletool, "dump", "manifest", f"--bundle={args.aab}"],
        check=False,
        capture_output=True,
        text=True,
    )
    if dump.returncode != 0:
        sys.exit(f"bundletool dump manifest failed:\n{dump.stdout}\n{dump.stderr}")
    debuggable = parse_aab_manifest_debuggable(dump.stdout, context=args.aab)
    if args.forbid_debuggable:
        check_aab_manifest_forbid_debuggable(dump.stdout, context=args.aab)

    if args.jarsigner:
        verify = subprocess.run(
            [args.jarsigner, "-J-Duser.language=en", "-J-Duser.country=US", "-verify", args.aab],
            capture_output=True,
            text=True,
            check=True,
        )
        if "jar verified." not in verify.stdout:
            sys.exit(f"AAB JAR signature verification failed:\n{verify.stdout}\n{verify.stderr}")

    expected_modules, mod_sos, mod_stored, mod_compressed = _collect_aab_module_expectations(
        args, base_stored_assets, base_compressed_assets
    )

    total_sos = 0
    total_assets = 0
    total_dexes = 0
    with zipfile.ZipFile(args.aab, "r") as zf:
        infos = {i.filename: i for i in zf.infolist()}
        for req in ("BundleConfig.pb", "base/manifest/AndroidManifest.xml", "base/resources.pb"):
            if req not in infos:
                sys.exit(f"AAB missing required entry: {req}")

        discovered_modules = sorted(
            k.split("/", 1)[0] for k in infos if k.endswith("/manifest/AndroidManifest.xml")
        )
        for mod in expected_modules:
            if mod not in discovered_modules:
                sys.exit(
                    f"AAB missing expected module '{mod}' (found modules: {discovered_modules})"
                )

        known_module_set = set(discovered_modules)
        for mod in discovered_modules:
            mod_dexes = sorted(
                k for k in infos if k.startswith(f"{mod}/dex/classes") and k.endswith(".dex")
            )
            if mod == "base" and not mod_dexes:
                sys.exit("AAB contains no base/dex/classes*.dex")
            total_dexes += len(mod_dexes)

            mod_all_sos = sorted(
                k for k in infos if k.startswith(f"{mod}/lib/") and k.endswith(".so")
            )
            for so in mod_sos.get(mod, []):
                aab_so = f"{mod}/{so}"
                if aab_so not in infos:
                    sys.exit(f"AAB missing build-declared native library: {aab_so}")
            for so in mod_all_sos:
                check_elf_16k(
                    zf,
                    so,
                    infos[so].file_size,
                    erofs_lib_prefix=args.erofs_lib_prefix,
                    erofs_note_name=args.erofs_note_name,
                    erofs_note_type=args.erofs_note_type,
                    erofs_note_version=args.erofs_note_version,
                )
            total_sos += len(mod_all_sos)

            mod_declared_assets = mod_stored.get(mod, []) + mod_compressed.get(mod, [])
            for asset in mod_declared_assets:
                aab_asset = f"{mod}/{asset}"
                if aab_asset not in infos:
                    sys.exit(f"AAB missing build-declared asset: {aab_asset}")
            total_assets += len(mod_declared_assets)

            check_no_raw_erofs_assets(
                infos,
                f"{mod}/assets/",
                erofs_lib_prefix=args.erofs_lib_prefix,
                context="AAB",
            )
            for zst in sorted(
                k for k in infos if k.startswith(f"{mod}/assets/") and k.endswith(".zst")
            ):
                check_zstd_asset(zf, zst)

            check_forbidden_asset_prefixes(infos, f"{mod}/assets/", args.forbidden_asset_prefix)

        for entry in args.required_nonempty_entry:
            prefix = entry.split("/", 1)[0] if "/" in entry else ""
            if prefix in known_module_set:
                aab_entry = entry
            elif prefix in ("assets", "lib", "res"):
                aab_entry = f"base/{entry}"
            else:
                aab_entry = f"base/root/{entry}"
            if aab_entry not in infos:
                sys.exit(f"AAB missing required entry: {aab_entry}")
            if aab_entry.endswith(".so"):
                if infos[aab_entry].file_size <= 0:
                    sys.exit(f"AAB required entry is empty: {aab_entry}")
            elif not zf.read(aab_entry).strip():
                sys.exit(f"AAB required entry is empty: {aab_entry}")

        if args.require_baseline_profile:
            check_baseline_profile(
                zf, infos, "BUNDLE-METADATA/com.android.tools.build.profiles", require_stored=False
            )

    built_apks_note = ""
    if args.verify_build_apks:
        built_count = _verify_bundletool_build_apks(args, expected_modules, mod_sos, mod_stored)
        built_apks_note = f", {built_count} bundletool split APKs verified"

    debuggable_tag = f", debuggable={str(debuggable).lower()}" if debuggable is not None else ""
    return (
        f"OK: audited {args.aab} ({len(discovered_modules)} module(s), {total_sos} 16KB .so, "
        f"{total_assets} build-derived assets, {total_dexes} DEX{built_apks_note}{debuggable_tag})\n"
    )


def main() -> int:
    p = argparse.ArgumentParser()
    add_common_audit_args(p)
    p.add_argument("--aab", required=True)
    p.add_argument("--bundletool", required=True)
    p.add_argument("--jarsigner", default="")
    p.add_argument("--expected-module", action="append", default=[])
    p.add_argument("--module-expected-so", action="append", default=[])
    p.add_argument("--module-expected-stored-asset", action="append", default=[])
    p.add_argument("--module-expected-compressed-asset", action="append", default=[])
    p.add_argument("--module-expected-stored-asset-dir", action="append", default=[])
    p.add_argument("--module-expected-compressed-asset-dir", action="append", default=[])
    p.add_argument("--verify-build-apks", action="store_true")
    p.add_argument("--aapt2", default="")
    p.add_argument("--zipalign", default="")
    p.add_argument("--keystore", default="")

    args = p.parse_args()
    expected_stored = list(args.expected_stored_asset) + collect_expected_dir_assets(
        args.expected_stored_asset_dir
    )
    expected_compressed = list(args.expected_compressed_asset) + collect_expected_dir_assets(
        args.expected_compressed_asset_dir
    )
    summary = audit_aab(args, expected_stored, expected_compressed)
    if args.out_report:
        with open(args.out_report, "w", encoding="utf-8") as rf:
            rf.write(summary)
    print(summary, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
