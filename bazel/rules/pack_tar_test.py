"""Regression tests for bazel/rules/pack_tar.py."""

from __future__ import annotations

import os
import tarfile
import tempfile
import unittest
from pathlib import Path

from bazel.rules import pack_tar


class PackTarTest(unittest.TestCase):
    def test_preserves_symlinked_directory_and_excludes_named_dirs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "src"
            (root / "real_dir").mkdir(parents=True)
            (root / "real_dir" / "hello.txt").write_bytes(b"hello")
            (root / "skip_me").mkdir()
            (root / "skip_me" / "ignored.txt").write_bytes(b"no")
            os.symlink("real_dir", root / "link_dir")
            os.symlink("real_dir/hello.txt", root / "link_file")

            out_tar = Path(tmp) / "out.tar"
            pack_tar.pack_tar(str(root), str(out_tar), {"skip_me"})

            with tarfile.open(out_tar, "r") as tf:
                by_name = {m.name: m for m in tf.getmembers()}

            self.assertNotIn("skip_me", by_name)
            self.assertIn("link_dir", by_name)
            self.assertTrue(by_name["link_dir"].issym())
            self.assertEqual(by_name["link_dir"].linkname, "real_dir")
            self.assertIn("link_file", by_name)
            self.assertTrue(by_name["link_file"].issym())
            self.assertEqual(by_name["link_file"].linkname, "real_dir/hello.txt")
            self.assertIn("real_dir/hello.txt", by_name)


if __name__ == "__main__":
    unittest.main()
