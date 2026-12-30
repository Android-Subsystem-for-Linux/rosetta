#!/usr/bin/env python3
"""Relinks AndroidManifest.xml with android:debuggable="false" via aapt2 without --debug-mode.

Replaces only AndroidManifest.xml inside a fastbuild-linked .ap_/.apk so Release APKs, Split Bases,
AABs, and Benchmark APKs never inherit aapt2 --debug-mode's forced android:debuggable="true" while
keeping all Kotlin/Java/KSP2/Hilt/AAPT2 library modules in a single shared fastbuild configuration.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import tempfile
import xml.etree.ElementTree as ET
import zipfile

_ANDROID_NS = "http://schemas.android.com/apk/res/android"
_ANDROID_DEBUGGABLE = f"{{{_ANDROID_NS}}}debuggable"


def patch_manifest_non_debuggable(manifest_path: str, out_manifest_path: str) -> None:
    """Writes a copy of `manifest_path` with <application android:debuggable="false">."""
    namespaces: dict[str, str] = {"android": _ANDROID_NS}
    for _event, ns in ET.iterparse(manifest_path, events=("start-ns",)):
        prefix, uri = str(ns[0]), str(ns[1])
        if uri not in namespaces.values() or prefix not in namespaces:
            namespaces[prefix] = uri
    for prefix, uri in namespaces.items():
        ET.register_namespace(prefix, uri)

    tree = ET.parse(manifest_path)
    root = tree.getroot()
    app = root.find("application")
    if app is None:
        raise ValueError(f"{manifest_path}: missing <application> element")

    existing = app.attrib.get(_ANDROID_DEBUGGABLE)
    if existing is not None and existing.strip().lower() not in ("false", "0", "0x0"):
        raise ValueError(
            f"{manifest_path}: release manifest must not hardcode android:debuggable={existing!r}"
        )
    app.set(_ANDROID_DEBUGGABLE, "false")
    tree.write(out_manifest_path, encoding="utf-8", xml_declaration=True)


def replace_zip_manifest(base_apk: str, manifest_bytes: bytes, out_apk: str) -> None:
    """Copies `base_apk` to `out_apk`, replacing only AndroidManifest.xml with `manifest_bytes`."""
    replaced = False
    with (
        zipfile.ZipFile(base_apk, "r") as zin,
        zipfile.ZipFile(out_apk, "w", compression=zipfile.ZIP_DEFLATED) as zout,
    ):
        for info in zin.infolist():
            new_info = zipfile.ZipInfo(filename=info.filename, date_time=info.date_time)
            new_info.compress_type = info.compress_type
            new_info.external_attr = info.external_attr
            new_info.create_system = info.create_system
            if info.filename == "AndroidManifest.xml":
                zout.writestr(new_info, manifest_bytes, compress_type=info.compress_type)
                replaced = True
            else:
                zout.writestr(new_info, zin.read(info.filename), compress_type=info.compress_type)
    if not replaced:
        raise ValueError(f"{base_apk}: missing AndroidManifest.xml entry")


def relink_release_manifest(
    *,
    aapt2: str,
    android_jar: str,
    resource_apk: str,
    base_apk: str,
    manifest: str,
    out_apk: str,
) -> None:
    with tempfile.TemporaryDirectory(prefix="relink-release-manifest-") as tmp_dir:
        patched_manifest = os.path.join(tmp_dir, "AndroidManifest.xml")
        patch_manifest_non_debuggable(manifest, patched_manifest)
        linked_manifest_apk = os.path.join(tmp_dir, "manifest_only.ap_")
        subprocess.run(
            [
                aapt2,
                "link",
                "--no-version-vectors",
                "-I",
                android_jar,
                "-I",
                resource_apk,
                "--manifest",
                patched_manifest,
                "-o",
                linked_manifest_apk,
            ],
            check=True,
        )
        with zipfile.ZipFile(linked_manifest_apk, "r") as zf:
            manifest_bytes = zf.read("AndroidManifest.xml")
    replace_zip_manifest(base_apk, manifest_bytes, out_apk)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aapt2", required=True)
    parser.add_argument("--android-jar", required=True)
    parser.add_argument("--resource-apk", required=True)
    parser.add_argument("--base-apk", required=True)
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--out-apk", required=True)
    args = parser.parse_args()
    relink_release_manifest(
        aapt2=args.aapt2,
        android_jar=args.android_jar,
        resource_apk=args.resource_apk,
        base_apk=args.base_apk,
        manifest=args.manifest,
        out_apk=args.out_apk,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
