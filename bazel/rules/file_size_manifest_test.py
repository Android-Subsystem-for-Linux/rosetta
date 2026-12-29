"""Unit tests for file_size_manifest_codegen."""

from __future__ import annotations

import tempfile
import unittest
import zipfile
from pathlib import Path

from bazel.rules import file_size_manifest_codegen as codegen


class FileSizeManifestCodegenTest(unittest.TestCase):
    def test_generates_deterministic_srcjar_sorted_by_name(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            b_file = root / "b.so"
            a_file = root / "a.so"
            b_file.write_bytes(b"12345")
            a_file.write_bytes(b"xyz")
            out = root / "manifest.srcjar"

            rc = codegen.main(
                [
                    "--package-name",
                    "com.example.pkg",
                    "--object-name",
                    "TestManifest",
                    "--srcjar-out",
                    str(out),
                    "--entry",
                    f"b.so={b_file}",
                    "--entry",
                    f"a.so={a_file}",
                ]
            )
            self.assertEqual(rc, 0)
            with zipfile.ZipFile(out, "r") as zf:
                self.assertEqual(zf.namelist(), ["com/example/pkg/TestManifest.kt"])
                info = zf.getinfo("com/example/pkg/TestManifest.kt")
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                text = zf.read(info).decode("utf-8")
            self.assertIn("object TestManifest {", text)
            self.assertIn('"a.so" to 3L,', text)
            self.assertIn('"b.so" to 5L,', text)
            self.assertLess(text.index('"a.so"'), text.index('"b.so"'))

    def test_rejects_duplicate_and_unsafe_entry_names(self) -> None:
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Bad", [("a.so", 1), ("a.so", 2)])
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Bad", [("../evil.so", 1)])
        with self.assertRaises(ValueError):
            codegen.validate_inputs("com.example", "Bad", [])


if __name__ == "__main__":
    unittest.main()
