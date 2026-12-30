"""Unit tests for APK/AAB debuggable gating and code-split base APK enforcement."""

from __future__ import annotations

import argparse
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

from bazel.rules import aab_audit, apk_audit, relink_release_manifest


class ApkAuditTest(unittest.TestCase):
    def test_parse_and_forbid_debuggable_xmltree(self) -> None:
        xml_true = (
            "N: android=http://schemas.android.com/apk/res/android\n"
            "  E: manifest (line=2)\n"
            "    E: application (line=6)\n"
            "      A: http://schemas.android.com/apk/res/android:debuggable(0x0101000f)"
            "=(type 0x12)0xffffffff\n"
        )
        xml_false = (
            "N: android=http://schemas.android.com/apk/res/android\n"
            "  E: manifest (line=2)\n"
            "    E: application (line=6)\n"
            "      A: http://schemas.android.com/apk/res/android:debuggable(0x0101000f)"
            "=(type 0x12)0x0\n"
        )
        xml_absent = (
            "N: android=http://schemas.android.com/apk/res/android\n"
            "  E: manifest (line=2)\n"
            "    E: application (line=6)\n"
            '      A: android:label(0x01010001)="App"\n'
        )
        xml_ref = (
            "N: android=http://schemas.android.com/apk/res/android\n"
            "  E: manifest (line=2)\n"
            "    E: application (line=6)\n"
            "      A: android:debuggable(0x0101000f)=@0x7f040001\n"
        )

        self.assertIs(apk_audit.parse_application_debuggable(xml_true), True)
        self.assertIs(apk_audit.parse_application_debuggable(xml_false), False)
        self.assertIsNone(apk_audit.parse_application_debuggable(xml_absent))

        apk_audit.check_forbid_debuggable(xml_false, context="release.apk")
        apk_audit.check_forbid_debuggable(xml_absent, context="release.apk")
        with self.assertRaises(SystemExit) as ctx_true:
            apk_audit.check_forbid_debuggable(xml_true, context="release.apk")
        self.assertIn('android:debuggable="true"', str(ctx_true.exception))

        with self.assertRaises(SystemExit) as ctx_ref:
            apk_audit.check_forbid_debuggable(xml_ref, context="release.apk")
        self.assertIn("Unrecognized android:debuggable", str(ctx_ref.exception))

    def test_aab_manifest_forbid_debuggable(self) -> None:
        manifest_true = (
            '<manifest xmlns:android="http://schemas.android.com/apk/res/android">'
            '<application android:debuggable="true" />'
            "</manifest>"
        )
        manifest_false = (
            '<manifest xmlns:android="http://schemas.android.com/apk/res/android">'
            '<application android:debuggable="false" />'
            "</manifest>"
        )
        manifest_absent = (
            '<manifest xmlns:android="http://schemas.android.com/apk/res/android">'
            "<application />"
            "</manifest>"
        )

        aab_audit.check_aab_manifest_forbid_debuggable(manifest_false, context="release.aab")
        aab_audit.check_aab_manifest_forbid_debuggable(manifest_absent, context="release.aab")
        with self.assertRaises(SystemExit) as ctx:
            aab_audit.check_aab_manifest_forbid_debuggable(manifest_true, context="release.aab")
        self.assertIn("android:debuggable='true'", str(ctx.exception))

    def test_code_feature_split_requires_base_apk_for_class_overlap(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            apk_path = Path(tmp) / "split.apk"
            with zipfile.ZipFile(apk_path, "w") as zf:
                zf.writestr("classes.dex", b"dex\n039\x00", compress_type=zipfile.ZIP_STORED)

            split_xml_with_code = (
                "  E: manifest (line=2)\n"
                '    A: split="audio"\n'
                "    A: android:isFeatureSplit(0x0101055b)=(type 0x12)0xffffffff\n"
                "    E: application (line=8)\n"
                "      A: android:hasCode(0x0101000c)=(type 0x12)0xffffffff\n"
            )
            split_xml_no_code = (
                "  E: manifest (line=2)\n"
                '    A: split="turnip"\n'
                "    A: android:isFeatureSplit(0x0101055b)=(type 0x12)0xffffffff\n"
                "    E: application (line=8)\n"
                "      A: android:hasCode(0x0101000c)=(type 0x12)0x0\n"
            )
            args = argparse.Namespace(
                apk=str(apk_path),
                zipalign="zipalign",
                apksigner="apksigner",
                aapt2="aapt2",
                min_process_prefix=[],
                expected_service_fgs_types=[],
                forbid_debuggable=False,
                require_feature_split=True,
                expected_split_name="audio",
                expected_so=[],
                erofs_lib_prefix="",
                erofs_note_name="",
                erofs_note_type="",
                erofs_note_version=1,
                forbidden_asset_prefix=[],
                forbidden_entry=[],
                required_nonempty_entry=[],
                require_baseline_profile=False,
                base_apk_no_class_overlap="",
            )

            sig_ok = subprocess.CompletedProcess(
                args=[],
                returncode=0,
                stdout="Verified using v3 scheme (APK Signature Scheme v3): true\n",
                stderr="",
            )
            with (
                mock.patch.object(subprocess, "run", return_value=sig_ok),
                mock.patch.object(subprocess, "check_output", return_value=split_xml_with_code),
                self.assertRaises(SystemExit) as ctx,
            ):
                apk_audit.audit_apk(args, [], [])
            self.assertIn("--base-apk-no-class-overlap", str(ctx.exception))

            # Pure-native split (hasCode=false, no DEX) succeeds without base_apk.
            no_code_apk = Path(tmp) / "turnip.apk"
            with zipfile.ZipFile(no_code_apk, "w") as zf:
                zf.writestr("AndroidManifest.xml", b"stub", compress_type=zipfile.ZIP_STORED)
            args.apk = str(no_code_apk)
            args.expected_split_name = "turnip"
            with (
                mock.patch.object(subprocess, "run", return_value=sig_ok),
                mock.patch.object(subprocess, "check_output", return_value=split_xml_no_code),
            ):
                summary = apk_audit.audit_apk(args, [], [])
            self.assertIn("split=turnip", summary)

    def test_relink_release_manifest_patches_xml_and_replaces_only_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src_xml = root / "AndroidManifest.xml"
            src_xml.write_text(
                '<?xml version="1.0" encoding="utf-8"?>\n'
                '<manifest xmlns:android="http://schemas.android.com/apk/res/android" '
                'package="com.example.app">\n'
                '  <application android:label="@string/app_name" />\n'
                "</manifest>\n",
                encoding="utf-8",
            )
            out_xml = root / "Patched.xml"
            relink_release_manifest.patch_manifest_non_debuggable(str(src_xml), str(out_xml))
            patched = out_xml.read_text(encoding="utf-8")
            self.assertIn('android:debuggable="false"', patched)
            self.assertIn('android:label="@string/app_name"', patched)

            hardcoded_true = root / "Bad.xml"
            hardcoded_true.write_text(
                '<?xml version="1.0" encoding="utf-8"?>\n'
                '<manifest xmlns:android="http://schemas.android.com/apk/res/android">\n'
                '  <application android:debuggable="true" />\n'
                "</manifest>\n",
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                relink_release_manifest.patch_manifest_non_debuggable(
                    str(hardcoded_true), str(out_xml)
                )

            base_apk = root / "base.ap_"
            out_apk = root / "out.ap_"
            with zipfile.ZipFile(base_apk, "w") as zf:
                zf.writestr(
                    "AndroidManifest.xml",
                    b"OLD_MANIFEST",
                    compress_type=zipfile.ZIP_DEFLATED,
                )
                zf.writestr("resources.arsc", b"ARSC_DATA", compress_type=zipfile.ZIP_STORED)
                zf.writestr("res/layout/a.xml", b"LAYOUT", compress_type=zipfile.ZIP_DEFLATED)

            relink_release_manifest.replace_zip_manifest(
                str(base_apk), b"NEW_MANIFEST", str(out_apk)
            )
            with zipfile.ZipFile(out_apk, "r") as zf:
                self.assertEqual(zf.read("AndroidManifest.xml"), b"NEW_MANIFEST")
                self.assertEqual(zf.read("resources.arsc"), b"ARSC_DATA")
                self.assertEqual(zf.getinfo("resources.arsc").compress_type, zipfile.ZIP_STORED)
                self.assertEqual(zf.read("res/layout/a.xml"), b"LAYOUT")
                self.assertEqual(zf.getinfo("res/layout/a.xml").compress_type, zipfile.ZIP_DEFLATED)


if __name__ == "__main__":
    unittest.main()
