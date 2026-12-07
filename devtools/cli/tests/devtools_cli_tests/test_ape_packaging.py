"""APE archive integrity, /zip/.args isolation, stdlib trimming, and runtime invariants."""

from __future__ import annotations

import os
import sys
import unittest
import zipfile

from devtools_cli._version import REVISION
from devtools_cli.platform_util import is_windows


class ApePackagingTest(unittest.TestCase):
    def test_runtime_isolation_and_protobuf_impl(self) -> None:
        self.assertEqual(sys.flags.isolated, 1)
        self.assertEqual(os.environ.get("PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION"), "python")
        self.assertEqual(os.environ.get("MULTIDICT_NO_EXTENSIONS"), "1")
        poisoned = os.environ.get("PYTHONPATH", "")
        if poisoned:
            for entry in poisoned.split(os.pathsep):
                self.assertNotIn(entry, sys.path)
        self.assertTrue(bool(REVISION))
        self.assertEqual(
            is_windows(),
            str(os.uname().sysname).lower().startswith("windows"),
        )

    def test_ape_zip_archive_structure(self) -> None:
        exe = sys.executable
        self.assertTrue(os.path.isfile(exe))
        with zipfile.ZipFile(exe, "r") as zf:
            self.assertIsNone(zf.testzip())
            names = set(zf.namelist())
            self.assertIn(".args", names)
            args_text = zf.read(".args").decode("utf-8")
            lines = [line.strip() for line in args_text.splitlines() if line.strip()]
            self.assertGreaterEqual(len(lines), 3)
            self.assertEqual(lines[0], "-I")
            self.assertEqual(lines[1], "-m")

            for forbidden in (
                "ensurepip/",
                "idlelib/",
                "tkinter/",
                "turtledemo/",
                "pydoc_data/",
                "config-3.",
                "share/man/",
            ):
                leaked = [n for n in names if forbidden in n]
                self.assertEqual(leaked, [], f"unexpected stripped stdlib entry: {forbidden}")
