"""Unit tests for process_manifest_codegen."""

from __future__ import annotations

import tempfile
import unittest
import zipfile
from pathlib import Path

from bazel.rules import process_manifest_codegen as codegen


class ProcessManifestCodegenTest(unittest.TestCase):
    def test_generates_manifest_and_constants_srcjar(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            manifest_out = tmp_dir / "slots.xml"
            srcjar_out = tmp_dir / "slots.srcjar"
            rc = codegen.main(
                [
                    "--package-name=com.example.proc",
                    "--object-name=WorkerSlotManifest",
                    "--component-prefix=WorkerSlot",
                    "--process-prefix=worker",
                    "--count=3",
                    f"--manifest-out={manifest_out}",
                    f"--srcjar-out={srcjar_out}",
                ]
            )
            self.assertEqual(rc, 0)
            xml = manifest_out.read_text(encoding="utf-8")
            self.assertIn(
                '<service android:name="com.example.proc.WorkerSlot0" '
                'android:process=":worker0" android:exported="false" />',
                xml,
            )
            self.assertIn(
                '<service android:name="com.example.proc.WorkerSlot2" '
                'android:process=":worker2" android:exported="false" />',
                xml,
            )
            self.assertEqual(xml.count("<service "), 3)

            with zipfile.ZipFile(srcjar_out, "r") as zf:
                names = zf.namelist()
                self.assertEqual(names, ["com/example/proc/WorkerSlotManifest.kt"])
                src = zf.read(names[0]).decode("utf-8")
                self.assertIn("const val COUNT: Int = 3", src)
                self.assertIn('const val CLASS_PREFIX: String = "com.example.proc.WorkerSlot"', src)
                self.assertIn('const val PROCESS_PREFIX: String = ":worker"', src)

    def test_rejects_invalid_inputs(self) -> None:
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Slots", "Slot", "worker", 0)
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Slots", "Slot", "worker", 1025)
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Slots", "Slot", "bad-name", 4)


if __name__ == "__main__":
    unittest.main()
