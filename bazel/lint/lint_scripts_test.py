"""Regression tests for bazel/lint/repo_layout_test.py and no_duplicate_deps.py."""

from __future__ import annotations

import ast
import json
import os
import re
import tempfile
import unittest
from pathlib import Path

from python.runfiles import runfiles

from bazel.lint import (
    android_versions_sync,
    dep_policy,
    host_test_intrusion_gate,
    kotlin_analysis_sync_test,
    repo_layout_test,
)

_VIOLATION_RE = re.compile(r"^\[([A-Z0-9_]+)\]\s+(.+?):\s+(.*)$")


def _parse_violations(errors: list[str]) -> list[tuple[str, str, str]]:
    parsed: list[tuple[str, str, str]] = []
    for err in errors:
        m = _VIOLATION_RE.match(err)
        if m is None:
            raise AssertionError(
                f"Unstructured lint error (expected '[CODE] subject: detail'): {err!r}"
            )
        parsed.append((m.group(1), m.group(2), m.group(3)))
    return parsed


class LintScriptsTest(unittest.TestCase):
    def _assert_violation(
        self,
        errors: list[str],
        code: str,
        subject: str,
        *detail_tokens: str,
    ) -> None:
        violations = _parse_violations(errors)
        matched = [
            v
            for v in violations
            if v[0] == code and v[1] == subject and all(tok in v[2] for tok in detail_tokens)
        ]
        self.assertTrue(
            matched,
            f"Expected violation ({code!r}, {subject!r}, tokens={detail_tokens!r}); got {violations}",
        )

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

        self.assertEqual(len(errors), 2, errors)
        self._assert_violation(errors, "AGENTS_WRONG_SYMLINK_TARGET", "bad/CLAUDE.md")
        self._assert_violation(errors, "AGENTS_DANGLING_SYMLINK", "dangling/CLAUDE.md")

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
        self.assertEqual(len(errors), 1, errors)
        self._assert_violation(errors, "DEP_NON_PURE_PYTHON_WHEEL", "multiver==1.0.0")

        # 2. _str_arg must never index backwards into call.args when pos == -1.
        expr = ast.parse('foo("positional_last")', mode="eval").body
        self.assertIsInstance(expr, ast.Call)
        assert isinstance(expr, ast.Call)
        self.assertIsNone(dep_policy.str_arg(expr, -1, "version"))
        self.assertEqual(dep_policy.str_arg(expr, 0, "name"), "positional_last")

    def test_check_cosmo_pypi_policy_enforces_pure_python_tags_and_download_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            mod_path = Path(tmp) / "MODULE.bazel"
            ok_src = (
                'pip = use_extension("@rules_python//python/extensions:pip.bzl", "pip")\n'
                'pip.default(platform = "cosmo_pure", os_name = "windows", arch_name = "x86_64", '
                'config_settings = [], whl_abi_tags = ["none"], whl_platform_tags = ["any"])\n'
                'pip.parse(hub_name = "cosmo_pypi", python_version = "3.14", '
                'target_platforms = ["cosmo_pure"], download_only = True, uv_lock = "//:uv.lock")\n'
            )
            ok_errors: list[str] = []
            dep_policy.check_cosmo_pypi_policy(
                [(mod_path, ok_src, ast.parse(ok_src, filename=str(mod_path)))], ok_errors
            )
            self.assertEqual(ok_errors, [])

            bad_src = (
                'pip = use_extension("@rules_python//python/extensions:pip.bzl", "pip")\n'
                'pip.default(platform = "cosmo_pure", whl_abi_tags = ["abi3", "none"], '
                'whl_platform_tags = ["any"])\n'
                'pip.parse(hub_name = "cosmo_pypi", python_version = "3.14", '
                'target_platforms = ["cosmo_pure", "linux_x86_64"], download_only = False)\n'
            )
            bad_errors: list[str] = []
            dep_policy.check_cosmo_pypi_policy(
                [(mod_path, bad_src, ast.parse(bad_src, filename=str(mod_path)))], bad_errors
            )
        self.assertEqual(len(bad_errors), 2, bad_errors)
        self._assert_violation(bad_errors, "DEP_COSMO_PURE_PLATFORM_POLICY", "cosmo_pure", "abi3")
        self._assert_violation(bad_errors, "DEP_COSMO_PYPI_POLICY", "cosmo_pypi", "linux_x86_64")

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
        self.assertTrue(any("grpc_java" in e and "GRPC_VERSION" in e for e in errors), errors)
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
        self._assert_violation(errors, "LAYOUT_MIXED_SRC_AND_LANG_DIR", "app/base/")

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
        self._assert_violation(
            errors,
            "DAG_FORBIDDEN_SIBLING_DEP",
            "runtime/sentry/kotlin/BUILD.bazel",
            "//runtime/executor/kotlin",
        )
        self._assert_violation(
            errors,
            "DAG_FORBIDDEN_CATEGORY_DEP",
            "devtools/kotlin/BUILD.bazel",
            "//runtime/sentry/kotlin",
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
        self._assert_violation(
            errors, "DEP_MAVEN_VERSION_DRIFT", "com.google.protobuf:protobuf-java"
        )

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
        self._assert_violation(bad_errors, "DEP_PNPM_ESBUILD_DRIFT", str(bad_lock), "0.27.9")

    @staticmethod
    def _run_module_boundaries(
        all_dirs: set[str],
        builds: dict[str, str],
        rules: dict[str, object] | None = None,
    ) -> list[str]:
        build_trees: dict[str, tuple[str, ast.Module]] = {}
        for pkg, content in builds.items():
            rel = f"{pkg}/BUILD.bazel" if pkg else "BUILD.bazel"
            build_trees[pkg] = (rel, ast.parse(content, filename=rel))
        errors: list[str] = []
        repo_layout_test._check_module_boundaries(
            all_dirs,
            set(build_trees.keys()),
            build_trees,
            errors,
            rules,
        )
        return errors

    def test_m1_kotlin_android_jvm_single_module_per_dir(self) -> None:
        # Allowed: kt_android_module (no srcs kw) + testonly kt_jvm_library + thin java_binary
        # + manifest-only android_library wrappers.
        ok_errors = self._run_module_boundaries(
            {"runtime", "runtime/demo", "runtime/demo/kotlin", "tools", "tools/cli"},
            {
                "runtime/demo/kotlin": (
                    'kt_android_module(name = "demo", custom_package = "com.example.demo")\n'
                    'android_library(name = "demo_res", manifest = "src/main/AndroidManifest.xml")\n'
                    'kt_jvm_library(name = "unit_tests_lib", testonly = True, srcs = glob(["src/test/kotlin/**/*.kt"]))\n'
                ),
                "tools/cli": (
                    'kt_jvm_library(name = "cli_lib", srcs = glob(["src/main/kotlin/**/*.kt"]))\n'
                    'java_binary(name = "cli_a", main_class = "a.Main", runtime_deps = [":cli_lib"])\n'
                    'java_binary(name = "cli_b", main_class = "b.Main", runtime_deps = [":cli_lib"])\n'
                ),
            },
        )
        self.assertEqual(ok_errors, [])

        # Rejected:
        # 1) kt_android_module without explicit srcs + non-testonly kt_jvm_library with srcs
        # 2) kt_android_module passing explicit srcs =
        # 3) testonly dual kt_android_library (e.g. tests/hilt pattern)
        # 4) glob(..., exclude = ...) slicing src/main/kotlin via _CONST
        bad_errors = self._run_module_boundaries(
            {"pkg", "pkg/a", "pkg/b", "pkg/c", "pkg/d"},
            {
                "pkg/a": (
                    'kt_android_module(name = "mod_a", custom_package = "com.example.a")\n'
                    'kt_jvm_library(name = "extra_jvm", srcs = ["src/main/kotlin/Extra.kt"])\n'
                ),
                "pkg/b": (
                    'kt_android_module(name = "mod_b", srcs = glob(["src/main/kotlin/**/*.kt"]), custom_package = "com.example.b")\n'
                ),
                "pkg/c": (
                    'kt_android_library(name = "base_impl", testonly = True, srcs = ["src/main/kotlin/Base.kt"])\n'
                    'kt_android_library(name = "split_impl", testonly = True, srcs = ["src/main/kotlin/Split.kt"])\n'
                ),
                "pkg/d": (
                    '_EXCL = ["src/main/kotlin/Api.kt"]\n'
                    '_SRCS = glob(["src/main/kotlin/**/*.kt"], exclude = _EXCL)\n'
                    'kt_jvm_library(name = "sliced", srcs = _SRCS)\n'
                ),
            },
        )
        self._assert_violation(
            bad_errors, "M1_DUPLICATE_JVM_ANDROID", "pkg/a/BUILD.bazel", "kt_jvm_library:extra_jvm"
        )
        self._assert_violation(
            bad_errors,
            "M1_KT_ANDROID_MODULE_EXPLICIT_SRCS",
            "pkg/b/BUILD.bazel",
            "kt_android_module:mod_b",
        )
        self._assert_violation(
            bad_errors,
            "M1_DUPLICATE_KT_ANDROID",
            "pkg/c/BUILD.bazel",
            "kt_android_library:base_impl",
        )
        self._assert_violation(
            bad_errors,
            "M1_MAIN_KOTLIN_GLOB_EXCLUDE",
            "pkg/d/BUILD.bazel",
            "kt_jvm_library:sliced",
        )

    def test_m2_container_leaf_separation_and_cross_subdir_srcs(self) -> None:
        # Allowed: standard internal roots, labels, and pure container with child packages.
        ok_errors = self._run_module_boundaries(
            {
                "tools",
                "tools/box",
                "tools/box/sub",
                "tools/box/sub/src",
                "tools/box/sub/src/main",
                "tools/box/sub/src/main/kotlin",
                "contracts",
                "contracts/proto",
            },
            {
                "tools/box": 'java_binary(name = "wrapper", main_class = "x.Main")\n',
                "tools/box/sub": (
                    'kt_jvm_library(name = "sub", srcs = glob(["src/main/kotlin/**/*.kt"]))\n'
                    'rust_binary(name = "probe", srcs = ["examples/probe.rs", "tests/helper.rs", "//other:gen.rs"])\n'
                ),
                "contracts/proto": (
                    'go_library(name = "p1", srcs = ["asl/hosted/a.pb.go"])\n'
                    'go_library(name = "p2", srcs = ["gobind/ir.pb.go"])\n'
                ),
            },
        )
        self.assertEqual(ok_errors, [])

        # Rejected: container with both src/main/kotlin and child pkg, plus cross-subdir srcs
        # (including via module-level const and select).
        bad_errors = self._run_module_boundaries(
            {
                "tools",
                "tools/mix",
                "tools/mix/src",
                "tools/mix/src/main",
                "tools/mix/src/main/kotlin",
                "tools/mix/child",
                "tests",
                "tests/gpu",
            },
            {
                "tools/mix": 'kt_jvm_library(name = "top", srcs = ["src/main/kotlin/Top.kt"])\n',
                "tools/mix/child": 'kt_jvm_library(name = "child", srcs = ["src/main/kotlin/Child.kt"])\n',
                "tests/gpu": (
                    '_GEN = ["build_tools/gen.rs"]\n'
                    'rust_binary(name = "gen", srcs = _GEN)\n'
                    'cc_binary(name = "vk", srcs = select({"@platforms//os:android": ["vkmark/stub.c"], "//conditions:default": []}))\n'
                    'py_binary(name = "pack", srcs = ["gfxbench/pack.py"])\n'
                ),
            },
        )
        self._assert_violation(
            bad_errors, "M2_MIXED_SRC_AND_CHILD_PKG", "tools/mix", "tools/mix/child"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "tests/gpu/BUILD.bazel", "build_tools/gen.rs"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "tests/gpu/BUILD.bazel", "vkmark/stub.c"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "tests/gpu/BUILD.bazel", "gfxbench/pack.py"
        )

    def test_m3_gradle_ide_sync_parity(self) -> None:
        self.assertEqual(repo_layout_test.to_gradle_path("app/base"), ":app:base")
        self.assertEqual(
            repo_layout_test.to_gradle_path("framework/foundation/kotlin/core"),
            ":framework-foundation-core",
        )
        self.assertEqual(
            repo_layout_test.to_gradle_path("runtime/graphics/kotlin/drivers/turnip"),
            ":runtime-graphics-drivers-turnip",
        )

        # Allowed: arbitrarily nested kotlin/ subpackages without intermediate directories,
        # plus manual/no-ide targets ignored.
        ok_errors = self._run_module_boundaries(
            {
                "app",
                "app/base",
                "runtime",
                "runtime/graphics",
                "runtime/graphics/kotlin",
                "runtime/graphics/kotlin/api",
                "runtime/graphics/kotlin/drivers",
                "runtime/graphics/kotlin/drivers/turnip",
                "runtime/graphics/kotlin/drivers/ignored",
            },
            {
                "app/base": 'kt_android_module(name = "base", custom_package = "com.example.app")\n',
                "runtime/graphics/kotlin/api": (
                    'kt_android_module(name = "api", custom_package = "com.example.api")\n'
                ),
                "runtime/graphics/kotlin/drivers/turnip": (
                    'kt_android_module(name = "turnip", custom_package = "com.example.turnip")\n'
                ),
                "runtime/graphics/kotlin/drivers/ignored": (
                    'kt_jvm_library(name = "manual_only", tags = ["manual"], srcs = ["src/main/kotlin/M.kt"])\n'
                    'android_library(name = "manifest_only", manifest = "src/main/AndroidManifest.xml")\n'
                ),
            },
        )
        self.assertEqual(ok_errors, [])

        # Rejected: duplicate flat Gradle path (kotlin-stripping collision and hyphen/slash collision).
        bad_errors = self._run_module_boundaries(
            {
                "dup",
                "dup/bar",
                "dup/kotlin",
                "dup/kotlin/bar",
                "flat",
                "flat/a-b",
                "flat/a",
                "flat/a/b",
            },
            {
                "dup/bar": 'kt_jvm_library(name = "bar1", srcs = ["src/main/kotlin/A.kt"])\n',
                "dup/kotlin/bar": 'kt_jvm_library(name = "bar2", srcs = ["src/main/kotlin/B.kt"])\n',
                "flat/a-b": 'kt_jvm_library(name = "ab1", srcs = ["src/main/kotlin/A.kt"])\n',
                "flat/a/b": 'kt_jvm_library(name = "ab2", srcs = ["src/main/kotlin/B.kt"])\n',
            },
        )
        self.assertEqual(len(bad_errors), 2, bad_errors)
        self._assert_violation(
            bad_errors, "M3_DUPLICATE_GRADLE_PATH", ":dup-bar", "dup/bar", "dup/kotlin/bar"
        )
        self._assert_violation(
            bad_errors, "M3_DUPLICATE_GRADLE_PATH", ":flat-a-b", "flat/a-b", "flat/a/b"
        )

    def test_m4_rust_go_python_single_module_per_dir(self) -> None:
        # Allowed: Rust shared crate_name across cdylib + rlib; Go generated .pb.go; single go_library + go_binary; single py_library.
        ok_errors = self._run_module_boundaries(
            {"rust_ok", "go_proto", "go_ok", "py_ok"},
            {
                "rust_ok": (
                    'rust_shared_library(name = "foo_so", crate_name = "foo", srcs = ["src/lib.rs"])\n'
                    'rust_library(name = "foo_host", crate_name = "foo", srcs = ["src/lib.rs"])\n'
                ),
                "go_proto": (
                    'go_library(name = "a_go", srcs = ["asl/a.pb.go"])\n'
                    'go_library(name = "b_go", srcs = ["asl/b.pb.go", "asl/b_grpc.pb.go"])\n'
                ),
                "go_ok": (
                    'go_library(name = "pkg_lib", srcs = ["pkg.go"])\n'
                    'go_binary(name = "pkg_bin", embed = [":pkg_lib"])\n'
                ),
                "py_ok": 'py_library(name = "only_lib", srcs = ["mod.py"])\n',
            },
        )
        self.assertEqual(ok_errors, [])

        # Rejected: distinct Rust crate_names, dual handwritten go_library, Go subdir .go, dual py_library.
        bad_errors = self._run_module_boundaries(
            {"rust_bad", "go_bad", "go_sub", "py_bad"},
            {
                "rust_bad": (
                    'rust_library(name = "core", srcs = ["src/lib.rs"])\n'
                    'rust_static_library(name = "other_raw", crate_name = "other", srcs = ["src/other.rs"])\n'
                ),
                "go_bad": (
                    'go_library(name = "lib_a", srcs = ["a.go"])\n'
                    'go_library(name = "lib_b", srcs = ["b.go"])\n'
                ),
                "go_sub": (
                    'go_library(name = "overlay", srcs = ["overlay/cases.go"])\n'
                    'go_binary(name = "runner", srcs = ["src/main.go"])\n'
                ),
                "py_bad": (
                    'py_library(name = "lib_one", srcs = ["one.py"])\n'
                    'py_library(name = "lib_two", srcs = ["two.py"])\n'
                ),
            },
        )
        self._assert_violation(
            bad_errors, "M4_MULTIPLE_RUST_CRATES", "rust_bad/BUILD.bazel", "core", "other"
        )
        self._assert_violation(
            bad_errors, "M4_MULTIPLE_GO_LIBRARIES", "go_bad/BUILD.bazel", "lib_a", "lib_b"
        )
        self._assert_violation(
            bad_errors, "M4_GO_SUBDIR_SRC", "go_sub/BUILD.bazel", "overlay/cases.go"
        )
        self._assert_violation(bad_errors, "M4_GO_SUBDIR_SRC", "go_sub/BUILD.bazel", "src/main.go")
        self._assert_violation(
            bad_errors, "M4_MULTIPLE_PY_LIBRARIES", "py_bad/BUILD.bazel", "lib_one", "lib_two"
        )

    def test_m4_go_cgo_whitelist(self) -> None:
        cgo_rules: dict[str, object] = {
            "allowed_go_cgo_prefixes": ["framework/foundation/go/"],
            "allowed_go_cgo_packages": [
                "framework/gobind/go",
                "runtime/sentry/go/pkg/hosted/host",
            ],
        }
        ok_errors = self._run_module_boundaries(
            {
                "framework/foundation/go/statx",
                "framework/gobind/go",
                "runtime/sentry/go/pkg/hosted/host",
                "framework/netstack/gateway",
                "tests/hosted/probe",
            },
            {
                "framework/foundation/go/statx": (
                    'go_library(name = "statx", srcs = ["statx.go"], cgo = True)\n'
                ),
                "framework/gobind/go": (
                    'go_library(name = "gobindrt", srcs = ["abi.go"], cgo = True)\n'
                ),
                "runtime/sentry/go/pkg/hosted/host": (
                    'go_library(name = "host", srcs = ["binder.go"], cgo = True)\n'
                ),
                "framework/netstack/gateway": (
                    'go_library(name = "gateway", srcs = ["dns.go"], cgo = False)\n'
                ),
                "tests/hosted/probe": (
                    'go_binary(name = "probe", srcs = ["main.go"], cgo = True)\n'
                ),
            },
            rules=cgo_rules,
        )
        self.assertEqual(ok_errors, [])

        bad_errors = self._run_module_boundaries(
            {"framework/netstack/gateway", "runtime/sentry/go/pkg/sentry/boot"},
            {
                "framework/netstack/gateway": (
                    "_USE_CGO = True\n"
                    'go_library(name = "gateway", srcs = ["dns.go"], cgo = _USE_CGO)\n'
                ),
                "runtime/sentry/go/pkg/sentry/boot": (
                    'go_test(name = "boot_test", srcs = ["boot_test.go"], '
                    'cgo = select({"@platforms//os:android": True, "//conditions:default": False}))\n'
                ),
            },
            rules=cgo_rules,
        )
        self._assert_violation(
            bad_errors, "M4_GO_CGO_FORBIDDEN", "framework/netstack/gateway/BUILD.bazel", "gateway"
        )
        self._assert_violation(
            bad_errors,
            "M4_GO_CGO_FORBIDDEN",
            "runtime/sentry/go/pkg/sentry/boot/BUILD.bazel",
            "boot_test",
        )

    def test_module_boundaries_bypass_hardening_regressions(self) -> None:
        # Allowed: Rust hyphenated target name defaults to underscored crate_name matching explicit
        # crate_name; filtered list comp over src/test/kotlin is allowed; manifest-only android_library
        # alongside kt_android_module is allowed.
        ok_errors = self._run_module_boundaries(
            {"rust_norm", "kt_test_filter", "contracts", "contracts/proto"},
            {
                "rust_norm": (
                    'rust_library(name = "foo-bar", srcs = ["src/lib.rs"])\n'
                    'rust_shared_library(name = "foo_bar_so", crate_name = "foo_bar", srcs = ["src/lib.rs"])\n'
                ),
                "kt_test_filter": (
                    'kt_android_module(name = "mod", custom_package = "com.example.mod")\n'
                    'android_library(name = "res_only", manifest = "src/main/AndroidManifest.xml")\n'
                    'kt_jvm_library(name = "t", testonly = True, srcs = [f for f in glob(["src/test/kotlin/**/*.kt"]) if "Slow" not in f])\n'
                ),
                "contracts/proto": ('jvm_proto_library(name = "p_jvm", deps = [":p"])\n'),
            },
        )
        self.assertEqual(ok_errors, [])

        # Rejected regressions covering all 6 review findings:
        # 1) android_library/android_binary with srcs alongside kt_android_module
        # 2) broad glob exclude ("src/main/**/*.kt", "**/*.kt") & ListComp filtering src/main/kotlin
        # 3) load(...) rule aliasing & loop-instantiated modules + dynamic Rust crate_names
        # 4) select(_VAR) dict variable indirection hiding cross-subdir srcs
        # 5) M3 IDE macro parity (gobind_android_library collision on flat Gradle path)
        # 6) test rules (go_test, rust_test, cc_test, py_test) & android_binary cross-subdir srcs
        #    plus rust_proc_macro conflicting crate_name
        bad_errors = self._run_module_boundaries(
            {
                "r1_and",
                "r2_broad",
                "r2_comp",
                "r3_alias",
                "r3_loop",
                "r3_rust_dyn",
                "r4_sel",
                "r5",
                "r5/sub",
                "r5/kotlin",
                "r5/kotlin/sub",
                "r6_tests",
                "r6_macro",
            },
            {
                "r1_and": (
                    'kt_android_module(name = "m", custom_package = "com.example.r1")\n'
                    'android_library(name = "extra_java", srcs = ["src/main/java/Extra.java"])\n'
                ),
                "r2_broad": (
                    'kt_jvm_library(name = "broad", srcs = glob(["src/main/**/*.kt"], exclude = ["src/main/kotlin/Api.kt"]))\n'
                    'kt_jvm_test(name = "star", srcs = glob(["**/*.kt"], exclude = ["Foo.kt"]))\n'
                ),
                "r2_comp": (
                    'kt_jvm_library(name = "lc", srcs = [f for f in glob(["src/main/kotlin/**/*.kt"]) if "Api" not in f])\n'
                ),
                "r3_alias": (
                    'load("@rules_kotlin//kotlin:android.bzl", klib = "kt_android_library")\n'
                    'klib(name = "a", srcs = ["src/main/kotlin/A.kt"])\n'
                    'klib(name = "b", srcs = ["src/main/kotlin/B.kt"])\n'
                ),
                "r3_loop": (
                    'for n in ["a", "b"]:\n'
                    '    py_library(name = n, srcs = [n + ".py"])\n'
                    '    kt_android_module(name = "kt_" + n, custom_package = "com.example." + n)\n'
                ),
                "r3_rust_dyn": (
                    'rust_library(name = "a_" + X, srcs = ["src/a.rs"])\n'
                    'rust_library(name = "b_" + Y, srcs = ["src/b.rs"])\n'
                ),
                "r4_sel": (
                    '_SEL = {"@platforms//os:android": ["vkmark/stub.c"], "//conditions:default": []}\n'
                    '_GO_SEL = {"@platforms//os:linux": ["overlay/a.go"], "//conditions:default": []}\n'
                    'cc_binary(name = "vk", srcs = select(_SEL))\n'
                    'go_library(name = "g", srcs = select(_GO_SEL))\n'
                ),
                "r5/sub": 'kt_jvm_library(name = "s", srcs = ["src/main/kotlin/S.kt"])\n',
                "r5/kotlin/sub": 'gobind_android_library(name = "g", ir = ":ir")\n',
                "r6_tests": (
                    'go_test(name = "gt", srcs = ["sub/x_test.go"])\n'
                    'rust_test(name = "rt", srcs = ["build_tools/t.rs"])\n'
                    'cc_test(name = "ct", srcs = ["vkmark/t.cc"])\n'
                    'py_test(name = "pt", srcs = ["gfxbench/t.py"])\n'
                    'android_binary(name = "ab", srcs = ["extra/App.java"])\n'
                ),
                "r6_macro": (
                    'rust_library(name = "core", srcs = ["src/lib.rs"])\n'
                    'rust_proc_macro(name = "derive", srcs = ["src/derive.rs"])\n'
                ),
            },
        )
        self._assert_violation(
            bad_errors,
            "M1_DUPLICATE_JVM_ANDROID",
            "r1_and/BUILD.bazel",
            "android_library:extra_java",
        )
        self._assert_violation(
            bad_errors,
            "M1_MAIN_KOTLIN_GLOB_EXCLUDE",
            "r2_broad/BUILD.bazel",
            "kt_jvm_library:broad",
        )
        self._assert_violation(
            bad_errors, "M1_MAIN_KOTLIN_GLOB_EXCLUDE", "r2_broad/BUILD.bazel", "kt_jvm_test:star"
        )
        self._assert_violation(
            bad_errors, "M1_MAIN_KOTLIN_FILTERED_COMP", "r2_comp/BUILD.bazel", "kt_jvm_library:lc"
        )
        self._assert_violation(
            bad_errors,
            "M1_DUPLICATE_KT_ANDROID",
            "r3_alias/BUILD.bazel",
            "kt_android_library:a",
        )
        self._assert_violation(
            bad_errors, "M4_LOOP_INSTANTIATION", "r3_loop/BUILD.bazel", "py_library"
        )
        self._assert_violation(
            bad_errors, "M1_LOOP_INSTANTIATION", "r3_loop/BUILD.bazel", "kt_android_module"
        )
        self._assert_violation(bad_errors, "M4_MULTIPLE_RUST_CRATES", "r3_rust_dyn/BUILD.bazel")
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "r4_sel/BUILD.bazel", "vkmark/stub.c"
        )
        self._assert_violation(bad_errors, "M4_GO_SUBDIR_SRC", "r4_sel/BUILD.bazel", "overlay/a.go")
        self._assert_violation(
            bad_errors, "M3_DUPLICATE_GRADLE_PATH", ":r5-sub", "r5/sub", "r5/kotlin/sub"
        )
        self._assert_violation(
            bad_errors, "M4_GO_SUBDIR_SRC", "r6_tests/BUILD.bazel", "sub/x_test.go"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "r6_tests/BUILD.bazel", "build_tools/t.rs"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "r6_tests/BUILD.bazel", "vkmark/t.cc"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "r6_tests/BUILD.bazel", "gfxbench/t.py"
        )
        self._assert_violation(
            bad_errors, "M2_CROSS_SUBDIR_SRC", "r6_tests/BUILD.bazel", "extra/App.java"
        )
        self._assert_violation(
            bad_errors,
            "M4_MULTIPLE_RUST_CRATES",
            "r6_macro/BUILD.bazel",
            "rust_proc_macro:derive",
        )

    def test_kotlin_analysis_sync_rejects_standalone_ktlint_and_uncovered_kt_pkg(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tool_ok.BUILD.bazel").write_text(
                'filegroup(name = "kt_srcs", srcs = glob(["src/main/kotlin/**/*.kt"]))\n',
                encoding="utf-8",
            )
            (root / "tool_stray.BUILD.bazel").write_text(
                'ktlint_test(name = "ktlint_test", srcs = glob(["src/main/kotlin/**/*.kt"]))\n',
                encoding="utf-8",
            )
            (root / "tool_missing.BUILD.bazel").write_text(
                'kt_jvm_library(name = "lib", srcs = ["src/main/kotlin/Foo.kt"])\n',
                encoding="utf-8",
            )
            manifest = root / "manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "tool_ok.BUILD.bazel": "tools/ok/BUILD.bazel",
                        "tool_stray.BUILD.bazel": "tools/stray/BUILD.bazel",
                        "tool_missing.BUILD.bazel": "tools/missing/BUILD.bazel",
                    }
                ),
                encoding="utf-8",
            )
            layout = root / "layout_manifest.json"
            layout.write_text(
                json.dumps(
                    {
                        "files": [
                            "tools/ok/src/main/kotlin/Ok.kt",
                            "tools/stray/src/main/kotlin/Stray.kt",
                            "tools/missing/src/main/kotlin/Foo.kt",
                        ]
                    }
                ),
                encoding="utf-8",
            )
            targets_bzl = root / "kotlin_analysis_targets.bzl"
            targets_bzl.write_text("KOTLIN_ANALYSIS_TARGETS = []\n", encoding="utf-8")
            lint_build = root / "lint.BUILD.bazel"
            lint_build.write_text(
                'ktlint_test(name = "ktlint_tools_test", srcs = ["//tools/ok:kt_srcs"])\n',
                encoding="utf-8",
            )
            errors = kotlin_analysis_sync_test.check_sync(manifest, targets_bzl, lint_build, layout)
        self.assertTrue(
            any("Standalone ktlint_test" in e and "//tools/stray:ktlint_test" in e for e in errors),
            errors,
        )
        self.assertTrue(
            any("missing :kt_srcs" in e and "//tools/missing" in e for e in errors),
            errors,
        )

    def test_kotlin_analysis_sync_rejects_uncovered_kt_file_in_existing_kt_srcs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tool_ok.BUILD.bazel").write_text(
                'filegroup(name = "kt_srcs", srcs = ["src/main/kotlin/Ok.kt"])\n',
                encoding="utf-8",
            )
            manifest = root / "manifest.json"
            manifest.write_text(
                json.dumps({"tool_ok.BUILD.bazel": "tools/ok/BUILD.bazel"}),
                encoding="utf-8",
            )
            layout = root / "layout_manifest.json"
            layout.write_text(
                json.dumps(
                    {
                        "files": [
                            "tools/ok/src/main/kotlin/Ok.kt",
                            "tools/ok/src/test/kotlin/MissedTest.kt",
                        ]
                    }
                ),
                encoding="utf-8",
            )
            kt_srcs_manifest = root / "kt_srcs_manifest.json"
            kt_srcs_manifest.write_text(
                json.dumps(["tools/ok/src/main/kotlin/Ok.kt"]),
                encoding="utf-8",
            )
            targets_bzl = root / "kotlin_analysis_targets.bzl"
            targets_bzl.write_text("KOTLIN_ANALYSIS_TARGETS = []\n", encoding="utf-8")
            lint_build = root / "lint.BUILD.bazel"
            lint_build.write_text(
                '_SHARD = ["//tools/ok:kt_srcs"]\n'
                'ktlint_test(name = "ktlint_tools_test", srcs = _SHARD)\n',
                encoding="utf-8",
            )
            errors = kotlin_analysis_sync_test.check_sync(
                manifest, targets_bzl, lint_build, layout, kt_srcs_manifest
            )
        self.assertTrue(
            any("tools/ok/src/test/kotlin/MissedTest.kt" in e for e in errors),
            errors,
        )

    def test_qodana_dockerfile_sync_detects_url_and_sha_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            versions = root / "android_versions.bzl"
            versions.write_text(
                'QODANA_MAJOR_VERSION = "2026.3"\nQODANA_BUILD = "263.8789.51"\n',
                encoding="utf-8",
            )
            url = "https://download.jetbrains.com/qodana/2026.3/qodana-QDJVMC-263.8789.51.tar.gz"
            lock = root / "MODULE.bazel.lock"
            lock.write_text(
                json.dumps(
                    {
                        "facts": {
                            "//bazel/rules:remote_deps.bzl%remote_deps": {
                                url: "aaa111",
                            }
                        }
                    }
                ),
                encoding="utf-8",
            )
            ok_df = root / "Dockerfile.ok"
            ok_df.write_text(
                f"FROM scratch\nARG QODANA_URL={url}\nARG QODANA_SHA256=aaa111\n",
                encoding="utf-8",
            )
            ok_errors: list[str] = []
            android_versions_sync.check_qodana_dockerfile_sync(ok_df, versions, lock, ok_errors)
            self.assertEqual(ok_errors, [])

            bad_sha_df = root / "Dockerfile.badsha"
            bad_sha_df.write_text(
                f"FROM scratch\nARG QODANA_URL={url}\nARG QODANA_SHA256=bbb222\n",
                encoding="utf-8",
            )
            bad_sha_errors: list[str] = []
            android_versions_sync.check_qodana_dockerfile_sync(
                bad_sha_df, versions, lock, bad_sha_errors
            )
            self.assertTrue(
                any("QODANA_SHA256" in e and "bbb222" in e for e in bad_sha_errors),
                bad_sha_errors,
            )

            bad_ver_df = root / "Dockerfile.badver"
            bad_ver_df.write_text(
                "FROM scratch\n"
                "ARG QODANA_URL=https://download.jetbrains.com/qodana/2026.2/qodana-QDJVMC-262.1.2.tar.gz\n"
                "ARG QODANA_SHA256=aaa111\n",
                encoding="utf-8",
            )
            bad_ver_errors: list[str] = []
            android_versions_sync.check_qodana_dockerfile_sync(
                bad_ver_df, versions, lock, bad_ver_errors
            )
            self.assertTrue(
                any("QODANA_MAJOR_VERSION" in e for e in bad_ver_errors), bad_ver_errors
            )
            self.assertTrue(any("QODANA_BUILD" in e for e in bad_ver_errors), bad_ver_errors)

    def test_go_lint_gotags_match_source_build(self) -> None:
        rf = runfiles.Create()
        self.assertIsNotNone(rf)
        assert rf is not None
        manifest_rloc = os.environ["STARLARK_MANIFEST"]
        manifest_path_str = rf.Rlocation(manifest_rloc)
        self.assertIsNotNone(manifest_path_str)
        assert manifest_path_str is not None
        manifest_path = Path(manifest_path_str)

        manifest: dict[str, str] = json.loads(manifest_path.read_text(encoding="utf-8"))
        rel_to_path = {rel: manifest_path.parent / staged for staged, rel in manifest.items()}
        specs: list[dict[str, str]] = json.loads(os.environ["GOTAGS_SYNC_SPEC"])
        self.assertTrue(specs, "GOTAGS_SYNC_SPEC must declare at least one gotags sync contract")

        for spec in specs:
            source_build = rel_to_path[spec["source_build"]]
            source_var = spec["source_var"]
            lint_build = rel_to_path[spec["lint_build"]]
            lint_target = spec["lint_target"]

            source_tree = ast.parse(
                source_build.read_text(encoding="utf-8"), filename=str(source_build)
            )
            source_tags: list[str] | None = None
            for stmt in source_tree.body:
                if (
                    isinstance(stmt, ast.Assign)
                    and len(stmt.targets) == 1
                    and isinstance(stmt.targets[0], ast.Name)
                    and stmt.targets[0].id == source_var
                ):
                    source_tags = ast.literal_eval(stmt.value)
            self.assertIsNotNone(source_tags, f"Missing {source_var} in {spec['source_build']}")

            lint_tree = ast.parse(lint_build.read_text(encoding="utf-8"), filename=str(lint_build))
            lint_tags: list[str] | None = None
            for stmt in lint_tree.body:
                if not (isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call)):
                    continue
                call = stmt.value
                if isinstance(call.func, ast.Name) and call.func.id == "golangci_lint_test":
                    name_kw = next((kw.value for kw in call.keywords if kw.arg == "name"), None)
                    if isinstance(name_kw, ast.Constant) and name_kw.value == lint_target:
                        gotags_kw = next(
                            (kw.value for kw in call.keywords if kw.arg == "gotags"), None
                        )
                        self.assertIsNotNone(gotags_kw)
                        assert gotags_kw is not None
                        lint_tags = ast.literal_eval(gotags_kw)
            self.assertEqual(
                lint_tags,
                source_tags,
                f"{lint_target}.gotags drifted from {spec['source_build']} {source_var}",
            )

    def test_m5_rejects_kotlin_host_probes_and_test_hooks(self) -> None:
        ok_src = (
            "package com.example\n"
            "import android.os.Build\n"
            "fun api33() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU\n"
            "fun preApi31() = Build.VERSION.SDK_INT < Build.VERSION_CODES.S\n"
        )
        ok_errors: list[str] = []
        host_test_intrusion_gate.check_source_text(
            "framework/demo/src/main/kotlin/Ok.kt", ok_src, ok_errors
        )
        self.assertEqual(ok_errors, [])

        bad_src = (
            '@SuppressLint("ObsoleteSdkInt")\n'
            "fun isHost() = Build.VERSION.SDK_INT == 0 || 0 < Build.VERSION.SDK_INT\n"
            "// Avoid mockable_android_jar crash\n"
            "@VisibleForTesting internal fun resetForTest() {}\n"
            "private var testCacheFactory: (() -> Any)? = null\n"
            "private var testRestoringCallback: (() -> Unit)? = null\n"
        )
        # Test paths are exempt even when using all patterns above.
        for test_path in (
            "framework/demo/src/test/kotlin/DemoTest.kt",
            "framework/demo/src/androidTest/kotlin/DemoAndroidTest.kt",
            "tests/demo/src/main/kotlin/Harness.kt",
        ):
            exempt_errors: list[str] = []
            host_test_intrusion_gate.check_source_text(test_path, bad_src, exempt_errors)
            self.assertEqual(exempt_errors, [], test_path)

        bad_errors: list[str] = []
        rel = "framework/demo/src/main/kotlin/Bad.kt"
        host_test_intrusion_gate.check_source_text(rel, bad_src, bad_errors)
        code = host_test_intrusion_gate.VIOLATION_CODE
        self._assert_violation(bad_errors, code, f"{rel}:1", "ObsoleteSdkInt")
        self._assert_violation(bad_errors, code, f"{rel}:2", "SDK_INT == 0")
        self._assert_violation(bad_errors, code, f"{rel}:3", "mockable_android_jar")
        self._assert_violation(bad_errors, code, f"{rel}:4", "VisibleForTesting")
        self._assert_violation(bad_errors, code, f"{rel}:5", "testCacheFactory")
        self._assert_violation(bad_errors, code, f"{rel}:6", "testRestoringCallback")

    def test_m5_rejects_go_test_hooks_and_skips_test_and_generated_files(self) -> None:
        src = "package demo\nfunc SetHostPageShiftForTesting(int) {}\n"
        for exempt in (
            "framework/demo/demo_test.go",
            "framework/demo/demo.pb.go",
            "framework/demo/demo_state_autogen.go",
            "tests/demo/helper.go",
        ):
            exempt_errors: list[str] = []
            host_test_intrusion_gate.check_source_text(exempt, src, exempt_errors)
            self.assertEqual(exempt_errors, [], exempt)

        errors: list[str] = []
        rel = "framework/demo/demo.go"
        host_test_intrusion_gate.check_source_text(rel, src, errors)
        self.assertEqual(len(errors), 1, errors)
        self._assert_violation(
            errors,
            host_test_intrusion_gate.VIOLATION_CODE,
            f"{rel}:2",
            "SetHostPageShiftForTesting",
        )

    def test_m5_rust_strips_cfg_test_and_rejects_non_android_test_fns(self) -> None:
        ok_rs = (
            '#[cfg(not(target_os = "android"))]\n'
            "// fn test_doc_mention_ignored()\n"
            "pub fn purge_allocator_memory() {}\n"
            "\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    const BRACE: &str = r#"}"#;\n'
            "    const CH: char = '}';\n"
            "    fn new_host_test<'a>(_x: &'a str) -> [u8; 4] { [0; 4] }\n"
            "}\n"
            "\n"
            '#[cfg(all(test, not(target_os = "android")))]\n'
            "fn new_host_test() -> [u8; 4] { [0; 4] }\n"
        )
        ok_errors: list[str] = []
        host_test_intrusion_gate.check_source_text("runtime/codec/rust/src/ok.rs", ok_rs, ok_errors)
        self.assertEqual(ok_errors, [])

        bad_rs = (
            "#[cfg(test)]\n"
            "mod tests { fn new_host_test() {} }\n"
            '#[cfg(not(target_os = "android"))]\n'
            "pub fn new_host_test() {}\n"
            '#[cfg(not(target_os = "android"))]\n'
            "mod host_stub {\n"
            "    pub fn make_test_frame() {}\n"
            "}\n"
            "pub fn helperForTest() {}\n"
        )
        bad_errors: list[str] = []
        rel = "runtime/codec/rust/src/bad.rs"
        host_test_intrusion_gate.check_source_text(rel, bad_rs, bad_errors)
        code = host_test_intrusion_gate.VIOLATION_CODE
        self.assertEqual(len(bad_errors), 3, bad_errors)
        self._assert_violation(bad_errors, code, f"{rel}:4", "new_host_test")
        self._assert_violation(bad_errors, code, f"{rel}:7", "make_test_frame")
        self._assert_violation(bad_errors, code, f"{rel}:9", "helperForTest")


if __name__ == "__main__":
    unittest.main()
