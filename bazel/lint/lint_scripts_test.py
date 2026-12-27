"""Regression tests for bazel/lint/repo_layout_test.py and no_duplicate_deps.py."""

from __future__ import annotations

import ast
import json
import os
import re
import tempfile
import unittest
from pathlib import Path

from bazel.lint import android_versions_sync, dep_policy, repo_layout_test


class LintScriptsTest(unittest.TestCase):
    def test_repo_layout_checks_claude_symlink_targets(self) -> None:
        rules = {
            "docs_dir": "docs",
            "agents_filename": "AGENTS.md",
            "agents_symlink_filename": "CLAUDE.md",
            "subsystems_docs_prefix": "docs/subsystems/",
            "code_header_marker": "对应代码：",
        }
        with tempfile.TemporaryDirectory() as tmp:
            extra_dir = Path(tmp)
            (extra_dir / "root_agents").write_text(
                "| [mod/AGENTS.md](mod/AGENTS.md) | ok |\n"
                "| [bad/AGENTS.md](bad/AGENTS.md) | wrong |\n"
                "| [dangling/AGENTS.md](dangling/AGENTS.md) | dangling |\n",
                encoding="utf-8",
            )
            extra_manifest = {"root_agents": "AGENTS.md"}
            all_files = [
                "AGENTS.md",
                "CLAUDE.md",
                "mod/AGENTS.md",
                "mod/CLAUDE.md",
                "bad/AGENTS.md",
                "bad/CLAUDE.md",
                "dangling/AGENTS.md",
                "dangling/CLAUDE.md",
            ]
            symlink_targets = {
                "CLAUDE.md": "AGENTS.md",
                "mod/CLAUDE.md": "mod/AGENTS.md",
                "bad/CLAUDE.md": "bad/CLAUDE.md",  # regular file or wrong target
                "dangling/CLAUDE.md": "",  # dangling symlink
            }
            errors: list[str] = []
            repo_layout_test._check_docs_and_agents(
                rules,
                {"mod", "bad", "dangling"},
                all_files,
                symlink_targets,
                extra_manifest,
                extra_dir,
                errors,
            )

        self.assertTrue(any("bad/CLAUDE.md" in e for e in errors), errors)
        self.assertTrue(any("dangling/CLAUDE.md" in e and "dangling" in e for e in errors), errors)
        self.assertFalse(any("mod/CLAUDE.md" in e for e in errors), errors)
        self.assertFalse(any("'CLAUDE.md'" in e for e in errors), errors)

    def test_no_duplicate_deps_checks_all_versions_in_uv_lock_and_rejects_negative_pos(
        self,
    ) -> None:
        # 1. Multi-version package: earlier entry has only platform wheel, later has pure wheel.
        uv_lock_text = """
[[package]]
name = "devtools-cli"
version = "0.1.0"
source = { editable = "devtools/python/cli" }
dependencies = [{ name = "multiver" }]

[[package]]
name = "multiver"
version = "1.0.0"
wheels = [{ url = "https://example.invalid/multiver-1.0.0-cp312-cp312-linux_x86_64.whl" }]

[[package]]
name = "multiver"
version = "2.0.0"
wheels = [{ url = "https://example.invalid/multiver-2.0.0-py3-none-any.whl" }]
"""
        with tempfile.TemporaryDirectory() as tmp:
            lock_path = Path(tmp) / "uv.lock"
            lock_path.write_text(uv_lock_text, encoding="utf-8")
            errors: list[str] = []
            dep_policy.check_uv_lock(
                lock_path,
                errors,
                pure_python_members=frozenset({"devtools-cli"}),
                pure_python_dev_groups=frozenset({"test"}),
            )
        self.assertTrue(
            any("multiver==1.0.0" in e and "py3-none-any.whl" in e for e in errors),
            errors,
        )

        # 2. _str_arg must never index backwards into call.args when pos == -1.
        expr = ast.parse('foo("positional_last")', mode="eval").body
        self.assertIsInstance(expr, ast.Call)
        assert isinstance(expr, ast.Call)
        self.assertIsNone(dep_policy.str_arg(expr, -1, "version"))
        self.assertEqual(dep_policy.str_arg(expr, 0, "name"), "positional_last")

    def test_android_versions_sync_walks_included_module_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sub").mkdir()
            (root / "versions.bzl").write_text(
                'KTLINT_VERSION = "2.0.0"\nGRPC_VERSION = "1.86.0"\nJNA_VERSION = "5.19.1"\n',
                encoding="utf-8",
            )
            (root / "MODULE.bazel").write_text(
                'include("//sub:deps.MODULE.bazel")\n',
                encoding="utf-8",
            )
            (root / "sub" / "deps.MODULE.bazel").write_text(
                '_ANY_VAR = "1.0.0"\n'
                "http_file(\n"
                '    name = "grpc_java",\n'
                '    url = "https://repo1.maven.org/maven2/io/grpc/protoc-gen-grpc-java/" + _ANY_VAR + "/protoc-gen-grpc-java-" + _ANY_VAR + "-linux-x86_64.exe",\n'
                ")\n"
                "http_file(\n"
                '    name = "ktlint_cli_all",\n'
                '    url = "https://repo1.maven.org/maven2/io/github/ktlint/core/ktlint-cli/2.0.0/ktlint-cli-2.0.0-all.jar",\n'
                ")\n"
                'maven.install(artifacts = ["net.java.dev.jna:jna:5.0.0"])\n',
                encoding="utf-8",
            )
            errors: list[str] = []
            android_versions_sync.check_android_versions_sync(
                root / "MODULE.bazel", root / "versions.bzl", errors
            )
        self.assertTrue(any("grpc_java URL" in e and "GRPC_VERSION" in e for e in errors), errors)
        self.assertTrue(any("net.java.dev.jna:jna" in e for e in errors), errors)
        self.assertFalse(any("ktlint_cli_all" in e for e in errors), errors)

    def test_repo_layout_rejects_mixed_src_and_lang_subdirs(self) -> None:
        rules = {
            "allowed_top_dirs": ["app"],
            "governed_categories": ["app"],
            "canonical_lang_dirs": ["kotlin", "ts", "assets"],
            "require_canonical_level2_under": [],
            "require_canonical_level1_under": [],
            "fixed_children": {},
        }
        errors: list[str] = []
        repo_layout_test._check_top_and_lang_dirs(
            rules,
            ["app"],
            [
                "app",
                "app/base",
                "app/base/src",
                "app/base/ts",
                "app/webui",
                "app/webui/ts",
                "app/webui/ts/src",
            ],
            errors,
        )
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("app/base/", errors[0])
        self.assertIn("'src/'", errors[0])

    def test_repo_layout_forbids_sibling_module_deps(self) -> None:
        rules = {
            "forbidden_category_deps": {"devtools": ["runtime"]},
            "forbid_sibling_module_deps": ["runtime"],
        }
        with tempfile.TemporaryDirectory() as tmp:
            repo_dir = Path(tmp)
            (repo_dir / "sentry_build").write_text(
                'kt_android_module(name = "sentry", deps = ["//runtime/sentry/go:lib", "//runtime/executor/kotlin"])\n',
                encoding="utf-8",
            )
            (repo_dir / "devtools_build").write_text(
                'kt_android_module(name = "devtools", deps = ["//runtime/sentry/kotlin"])\n',
                encoding="utf-8",
            )
            manifest = {
                "sentry_build": "runtime/sentry/kotlin/BUILD.bazel",
                "devtools_build": "devtools/kotlin/BUILD.bazel",
            }
            errors: list[str] = []
            repo_layout_test._check_starlark_dag_and_docs_refs(rules, manifest, repo_dir, errors)

        self.assertEqual(len(errors), 2, errors)
        self.assertTrue(
            any("runtime/sentry/" in e and "//runtime/executor/kotlin" in e for e in errors),
            errors,
        )
        self.assertTrue(
            any(
                "devtools/kotlin/BUILD.bazel" in e and "//runtime/sentry/kotlin" in e
                for e in errors
            ),
            errors,
        )

    def test_go_generated_filters_and_banned_modules(self) -> None:
        for mod in ("cmake", "ninja", "make"):
            self.assertIn(mod, dep_policy.BANNED_MODULES)

        runfiles = os.environ.get("RUNFILES_DIR") or os.environ.get("TEST_SRCDIR")
        if runfiles:
            root = Path(runfiles) / os.environ.get("TEST_WORKSPACE", "_main")
        else:
            root = Path(__file__).resolve().parents[2]
        expected = ".*(_state_autogen|abi_generated|dbus_generated|\\.pb)\\.go$"
        golangci_yml = (root / ".golangci.yml").read_text(encoding="utf-8")
        self.assertEqual(golangci_yml.count(f"'{expected}'"), 2)

        format_py = (root / "bazel/lint/format.py").read_text(encoding="utf-8")
        golangci_bzl = (root / "bazel/rules/golangci.bzl").read_text(encoding="utf-8")
        for sfx in ("_state_autogen.go", "abi_generated.go", "dbus_generated.go", ".pb.go"):
            self.assertIn(f'"{sfx}"', format_py)
            self.assertIn(f'"{sfx}"', golangci_bzl)
        self.assertFalse(re.search(r'"_autogen"\s+not\s+in', golangci_bzl))

    def test_check_maven_overlap_allows_explicit_variants_and_rejects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            android_lock = root / "android.json"
            tools_lock = root / "tools.json"
            android_lock.write_text(
                json.dumps(
                    {
                        "artifacts": [
                            ["net.java.dev.jna:jna:5.19.1@aar", "h1", 0, {}],
                            ["com.google.guava:guava:33.7.2-android", "h2", 0, {}],
                            ["com.google.protobuf:protobuf-java:4.37.1", "h3", 0, {}],
                        ]
                    }
                ),
                encoding="utf-8",
            )
            tools_lock.write_text(
                json.dumps(
                    {
                        "artifacts": [
                            ["net.java.dev.jna:jna:5.19.1", "h4", 0, {}],
                            ["com.google.guava:guava:33.7.2-jre", "h5", 0, {}],
                            ["com.google.protobuf:protobuf-java:3.25.5", "h6", 0, {}],
                        ]
                    }
                ),
                encoding="utf-8",
            )
            errors: list[str] = []
            dep_policy.check_maven_overlap(android_lock, tools_lock, errors)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("com.google.protobuf:protobuf-java", errors[0])

    def test_check_pnpm_esbuild_sync_detects_version_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mod_path = root / "MODULE.bazel"
            mod_src = (
                'esbuild = use_extension("@aspect_rules_esbuild//esbuild:extensions.bzl", "esbuild")\n'
                'esbuild.toolchain(name = "esbuild", esbuild_version = "0.28.2")\n'
            )
            mod_files = [(mod_path, mod_src, ast.parse(mod_src, filename=str(mod_path)))]
            ok_lock = root / "ok.yaml"
            ok_lock.write_text("  esbuild@0.28.2:\n    resolution: {}\n", encoding="utf-8")
            bad_lock = root / "bad.yaml"
            bad_lock.write_text(
                "  'esbuild@0.27.9':\n    resolution: {}\n  esbuild@0.28.2:\n    resolution: {}\n",
                encoding="utf-8",
            )
            ok_errors: list[str] = []
            bad_errors: list[str] = []
            dep_policy.check_pnpm_esbuild_sync(mod_files, ok_lock, ok_errors)
            dep_policy.check_pnpm_esbuild_sync(mod_files, bad_lock, bad_errors)
        self.assertEqual(ok_errors, [])
        self.assertEqual(len(bad_errors), 1, bad_errors)
        self.assertIn("0.27.9", bad_errors[0])


if __name__ == "__main__":
    unittest.main()
