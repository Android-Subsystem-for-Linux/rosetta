#!/usr/bin/env python3
"""Repository layout, docs purity, AGENTS bijection, and acyclic DAG lint gate."""

from __future__ import annotations

import argparse
import ast
import json
import re
import sys
from pathlib import Path
from typing import Any, NamedTuple, override

from bazel.lint import host_test_intrusion_gate

_LABEL_RE = re.compile(r"^(?:@@|@)?//([a-zA-Z0-9_./-]*)(?::([a-zA-Z0-9_./+-]+))?$")
_DOCS_LABEL_RE = re.compile(r"^(?:@@|@[a-zA-Z0-9_.-]*)?//docs(/|:|$)")
_MD_LINK_RE = re.compile(r"\[[^\]]+\]\(([^)]+)\)")
_BACKTICK_RE = re.compile(r"`([^`]+)`")
_KT_SRC_ROOT_RE = re.compile(r"(?:^|/)src/(?:main|test|androidTest)/kotlin/.+\.kt$")
_SKIP_STARLARK_KWS = frozenset(
    {
        "visibility",
        "default_visibility",
        "packages",
        "tags",
        "compatible_with",
        "target_compatible_with",
        "exec_compatible_with",
        "licenses",
        "default_package_metadata",
    }
)
_SKIP_STARLARK_CALLS = frozenset({"package_group", "package", "exports_files"})

_KT_ANDROID_MODULE_RULES = frozenset(
    {
        "kt_android_module",
        "kt_android_library",
        "ksp2_kt_android_library",
    }
)
_JVM_ANDROID_SOURCE_RULES = _KT_ANDROID_MODULE_RULES | frozenset(
    {
        "android_library",
        "android_binary",
        "kt_jvm_library",
        "kt_jvm_binary",
        "java_library",
        "java_binary",
    }
)
_KT_GLOB_EXCLUDE_RULES = _KT_ANDROID_MODULE_RULES | frozenset(
    {
        "android_library",
        "android_binary",
        "kt_jvm_library",
        "kt_jvm_binary",
        "kt_jvm_test",
    }
)
_STD_INTERNAL_SRC_ROOTS = frozenset(
    {
        "src",
        "include",
        "interop",
        "asm",
        "bridge",
        "tests",
        "test",
        "examples",
        "assets",
    }
)
_SOURCE_COMPILING_RULES = frozenset(
    {
        "kt_android_module",
        "kt_android_library",
        "ksp2_kt_android_library",
        "kt_jvm_library",
        "kt_jvm_binary",
        "kt_jvm_test",
        "android_library",
        "android_binary",
        "java_library",
        "java_binary",
        "java_test",
        "go_library",
        "go_binary",
        "go_test",
        "rust_library",
        "rust_shared_library",
        "rust_static_library",
        "rust_proc_macro",
        "rust_binary",
        "rust_test",
        "cc_library",
        "cc_binary",
        "cc_test",
        "py_library",
        "py_binary",
        "py_test",
        "ts_project",
        "js_library",
    }
)
_IDE_ALWAYS_RULES = frozenset(
    {
        "kt_android_module",
        "kt_android_library",
        "ksp2_kt_android_library",
        "kt_jvm_library",
        "kt_jvm_test",
        "kt_jvm_binary",
        "hilt_compile_components",
        "gobind_android_library",
        "uniffi_android_library",
        "jvm_proto_library",
        "jvm_grpc_kotlin_proto_library",
    }
)
_IDE_SRCS_RULES = frozenset(
    {
        "android_library",
        "android_binary",
        "java_library",
        "java_test",
        "java_binary",
    }
)
_IDE_SKIP_TAGS = frozenset({"manual", "no-ide"})
_RUST_LIB_RULES = frozenset(
    {
        "rust_library",
        "rust_shared_library",
        "rust_static_library",
        "rust_proc_macro",
    }
)


class _SrcsInfo(NamedTuple):
    strings: list[str]
    globs: list[ast.Call]
    filtered_globs: list[ast.Call]
    has_filtered_main_kotlin: bool
    has_unknown: bool


class _NamedCall(NamedTuple):
    fn: str
    name: str
    is_dynamic_name: bool
    in_loop: bool
    call: ast.Call


def _load_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _fmt_violation(code: str, subject: str, detail: str) -> str:
    return f"[{code}] {subject}: {detail}"


def _check_top_and_lang_dirs(
    rules: dict[str, Any],
    top_dirs: list[str],
    all_dirs: list[str],
    errors: list[str],
) -> None:
    allowed_top = set(rules["allowed_top_dirs"])
    errors.extend(
        _fmt_violation(
            "LAYOUT_DISALLOWED_TOP_DIR",
            f"{d}/",
            f"disallowed top-level directory (allowed: {sorted(allowed_top)})",
        )
        for d in top_dirs
        if d not in allowed_top
    )

    governed = set(rules["governed_categories"])
    canonical = set(rules["canonical_lang_dirs"])
    req_l2 = set(rules["require_canonical_level2_under"])
    req_l1 = set(rules["require_canonical_level1_under"])
    fixed_children: dict[str, set[str]] = {k: set(v) for k, v in rules["fixed_children"].items()}
    code_langs = canonical - {"assets"}
    module_children: dict[str, set[str]] = {}

    for d in all_dirs:
        parts = d.split("/")
        cat = parts[0]
        if cat in governed and len(parts) == 3:
            module_children.setdefault(f"{parts[0]}/{parts[1]}", set()).add(parts[2])
        if cat in req_l1 and len(parts) == 2 and parts[1] not in canonical:
            errors.append(
                _fmt_violation(
                    "LAYOUT_NON_CANONICAL_LANG_DIR",
                    f"{d}/",
                    f"must use a canonical language name ({sorted(canonical)})",
                )
            )
        if cat in req_l2 and len(parts) == 3 and parts[2] not in canonical:
            errors.append(
                _fmt_violation(
                    "LAYOUT_NON_CANONICAL_LANG_DIR",
                    f"{d}/",
                    f"must use a canonical language name ({sorted(canonical)})",
                )
            )
        parent = "/".join(parts[:-1])
        if parent in fixed_children and parts[-1] not in fixed_children[parent]:
            errors.append(
                _fmt_violation(
                    "LAYOUT_FORBIDDEN_CHILD_DIR",
                    f"{d}/",
                    f"not allowed under '{parent}/' (allowed: {sorted(fixed_children[parent])})",
                )
            )

    for mod, children in sorted(module_children.items()):
        lang_dirs = sorted(children & code_langs)
        if "src" in children and lang_dirs:
            errors.append(
                _fmt_violation(
                    "LAYOUT_MIXED_SRC_AND_LANG_DIR",
                    f"{mod}/",
                    f"mixes 'src/' with language subdirectory(ies) {lang_dirs}; "
                    "use canonical language subdirectories or separate single-language modules",
                )
            )


def _check_source_placement(
    rules: dict[str, Any],
    all_files: list[str],
    errors: list[str],
) -> None:
    governed = set(rules["governed_categories"])
    forbidden_exts: dict[str, set[str]] = {
        k: set(v) for k, v in rules["lang_dir_forbidden_exts"].items()
    }

    for rel in all_files:
        p = Path(rel)
        if p.suffix == ".kt" and not _KT_SRC_ROOT_RE.search(rel):
            errors.append(
                _fmt_violation(
                    "LAYOUT_KOTLIN_SRC_ROOT",
                    rel,
                    "Kotlin source must live under src/{main,test,androidTest}/kotlin/",
                )
            )

        parts = rel.split("/")
        if len(parts) >= 3 and parts[0] in governed:
            # Check module-level language bucket (depth 1 for devtools, depth 2 for runtime/framework/etc.)
            for idx in (1, 2):
                if idx < len(parts) - 1 and parts[idx] in forbidden_exts:
                    if p.suffix in forbidden_exts[parts[idx]]:
                        errors.append(
                            _fmt_violation(
                                "LAYOUT_CROSS_LANG_FILE",
                                rel,
                                f"cross-language file is forbidden inside '{parts[idx]}/'",
                            )
                        )
                    break


def _check_docs_and_agents(
    rules: dict[str, Any],
    all_dirs: set[str],
    all_files: list[str],
    symlink_targets: dict[str, str],
    extra_manifest: dict[str, str],
    extra_repo_dir: Path,
    errors: list[str],
) -> None:
    docs_prefix = rules["docs_dir"] + "/"
    for rel in all_files:
        if rel.startswith(docs_prefix):
            name = Path(rel).name
            if name in ("BUILD", "BUILD.bazel") or name.endswith(".bzl"):
                errors.append(
                    _fmt_violation("DOCS_BAZEL_FILE", rel, "docs tree must not contain Bazel files")
                )

    # 1. Verify AGENTS.md <-> CLAUDE.md bijection and root AGENTS.md index bijection.
    agents_name: str = rules["agents_filename"]
    symlink_name: str = rules["agents_symlink_filename"]
    file_set = set(all_files)

    agents_files = sorted(f for f in all_files if Path(f).name == agents_name)
    symlink_files = sorted(f for f in all_files if Path(f).name == symlink_name)

    for af in agents_files:
        sibling = str(Path(af).parent / symlink_name) if "/" in af else symlink_name
        if sibling not in file_set:
            errors.append(
                _fmt_violation("AGENTS_MISSING_SYMLINK", af, f"missing sibling symlink '{sibling}'")
            )
    for sf in symlink_files:
        sibling = str(Path(sf).parent / agents_name) if "/" in sf else agents_name
        if sibling not in file_set:
            errors.append(_fmt_violation("AGENTS_ORPHAN_SYMLINK", sf, f"no matching '{sibling}'"))
        if sf not in symlink_targets:
            errors.append(
                _fmt_violation("AGENTS_MISSING_SYMLINK_META", sf, "missing symlink target metadata")
            )
        else:
            target = symlink_targets[sf]
            if not target:
                errors.append(
                    _fmt_violation(
                        "AGENTS_DANGLING_SYMLINK",
                        sf,
                        f"dangling symlink (expected '{agents_name}')",
                    )
                )
            elif target != sibling:
                errors.append(
                    _fmt_violation(
                        "AGENTS_WRONG_SYMLINK_TARGET",
                        sf,
                        f"must point to '{sibling}', got '{target}'",
                    )
                )

    rel_to_staged = {rel: extra_repo_dir / staged for staged, rel in extra_manifest.items()}
    root_agents_path = rel_to_staged.get(agents_name)
    if root_agents_path is None:
        errors.append(
            _fmt_violation("AGENTS_MISSING_ROOT", agents_name, "not staged in extra_manifest")
        )
    else:
        indexed_agents: set[str] = set()
        for line in root_agents_path.read_text(encoding="utf-8").splitlines():
            if not line.lstrip().startswith("|"):
                continue
            for link in _MD_LINK_RE.findall(line):
                clean = link.split("#", 1)[0]
                if clean.endswith("/" + agents_name):
                    indexed_agents.add(clean)
        actual_sub_agents = {f for f in agents_files if f != agents_name}
        errors.extend(
            _fmt_violation(
                "AGENTS_UNINDEXED_MODULE",
                missing,
                f"missing from root {agents_name} module rules table",
            )
            for missing in sorted(actual_sub_agents - indexed_agents)
        )
        errors.extend(
            _fmt_violation(
                "AGENTS_STALE_INDEX_ENTRY",
                stale,
                f"indexed by root {agents_name} but does not exist",
            )
            for stale in sorted(indexed_agents - actual_sub_agents)
        )

    # 2. Verify every docs/subsystems/**/*.md has a valid code-ownership header.
    subsystems_prefix: str = rules["subsystems_docs_prefix"]
    marker: str = rules["code_header_marker"]
    subsystems_docs = sorted(
        f for f in all_files if f.startswith(subsystems_prefix) and f.endswith(".md")
    )
    for doc_rel in subsystems_docs:
        staged_path = rel_to_staged.get(doc_rel)
        if staged_path is None:
            errors.append(
                _fmt_violation("DOCS_MISSING_MANIFEST", doc_rel, "missing from extra_manifest")
            )
            continue
        lines = staged_path.read_text(encoding="utf-8").splitlines()
        header_line = next((ln for ln in lines[:12] if marker in ln), None)
        if header_line is None:
            errors.append(
                _fmt_violation("DOCS_MISSING_CODE_HEADER", doc_rel, f"missing '{marker}' header")
            )
            continue
        code_paths = _BACKTICK_RE.findall(header_line.split(marker, 1)[1])
        if not code_paths:
            errors.append(
                _fmt_violation("DOCS_EMPTY_CODE_HEADER", doc_rel, f"'{marker}' lists no code paths")
            )
            continue
        for cp in code_paths:
            norm = cp.rstrip("/")
            if norm not in all_dirs and norm not in file_set:
                errors.append(
                    _fmt_violation(
                        "DOCS_INVALID_CODE_PATH",
                        doc_rel,
                        f"references non-existent code path '{cp}'",
                    )
                )


class _StarlarkLabelExtractor(ast.NodeVisitor):
    """Collects dependency-bearing label strings while ignoring visibility metadata."""

    def __init__(self) -> None:
        self.dep_labels: list[tuple[str, str]] = []
        self.all_strings: list[str] = []

    @override
    def visit_Call(self, node: ast.Call) -> None:
        if isinstance(node.func, ast.Name) and node.func.id in _SKIP_STARLARK_CALLS:
            return
        for arg in node.args:
            self.visit(arg)
        for kw in node.keywords:
            if kw.arg in _SKIP_STARLARK_KWS:
                continue
            self.visit(kw.value)

    @override
    def visit_Assign(self, node: ast.Assign) -> None:
        names = [t.id.lower() for t in node.targets if isinstance(t, ast.Name)]
        if any("visibility" in n for n in names):
            return
        self.visit(node.value)

    @override
    def visit_Constant(self, node: ast.Constant) -> None:
        if isinstance(node.value, str):
            self.all_strings.append(node.value)
            m = _LABEL_RE.match(node.value)
            if m:
                self.dep_labels.append((node.value, m.group(1)))


def _collect_pkg_targets(tree: ast.Module) -> tuple[set[str], bool]:
    targets: set[str] = set()
    has_dynamic_name = False
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        for kw in node.keywords:
            if kw.arg == "name":
                if isinstance(kw.value, ast.Constant) and isinstance(kw.value.value, str):
                    targets.add(kw.value.value)
                else:
                    has_dynamic_name = True
        if isinstance(node.func, ast.Name) and node.func.id == "exports_files":
            val = (
                node.args[0]
                if node.args
                else next((kw.value for kw in node.keywords if kw.arg == "srcs"), None)
            )
            if isinstance(val, (ast.List, ast.Tuple)):
                targets.update(
                    elt.value
                    for elt in val.elts
                    if isinstance(elt, ast.Constant) and isinstance(elt.value, str)
                )
    return targets, has_dynamic_name


def _check_starlark_dag_and_docs_refs(
    rules: dict[str, Any],
    starlark_manifest: dict[str, str],
    starlark_repo_dir: Path,
    errors: list[str],
    build_trees: dict[str, tuple[str, ast.Module]] | None = None,
) -> tuple[set[str], dict[str, set[str]], set[str]]:
    forbidden_cat: dict[str, set[str]] = {
        k: set(v) for k, v in rules["forbidden_category_deps"].items()
    }
    forbid_sibling_cats: set[str] = set(rules.get("forbid_sibling_module_deps", []))

    bazel_packages: set[str] = {""}
    pkg_targets: dict[str, set[str]] = {}
    dynamic_target_pkgs: set[str] = set()
    for staged, rel in sorted(starlark_manifest.items(), key=lambda kv: kv[1]):
        src_path = starlark_repo_dir / staged
        tree = ast.parse(src_path.read_text(encoding="utf-8"), filename=rel)

        p = Path(rel)
        if p.name in ("BUILD", "BUILD.bazel"):
            pkg = p.parent.as_posix() if p.parent.as_posix() != "." else ""
            bazel_packages.add(pkg)
            if build_trees is not None:
                build_trees[pkg] = (rel, tree)
            targets, has_dynamic = _collect_pkg_targets(tree)
            pkg_targets[pkg] = targets
            if has_dynamic:
                dynamic_target_pkgs.add(pkg)

        # Check all string literals for forbidden //docs references.
        errors.extend(
            _fmt_violation(
                "DOCS_STARLARK_REF",
                rel,
                f"must not reference docs target '{node.value}'",
            )
            for node in ast.walk(tree)
            if isinstance(node, ast.Constant)
            and isinstance(node.value, str)
            and _DOCS_LABEL_RE.match(node.value)
        )

        extractor = _StarlarkLabelExtractor()
        extractor.visit(tree)

        src_parts = rel.split("/")
        src_cat = src_parts[0] if len(src_parts) > 1 else ""
        for raw, pkg in extractor.dep_labels:
            if not pkg:
                continue
            dst_parts = pkg.split("/")
            dst_cat = dst_parts[0]
            if dst_cat in forbidden_cat.get(src_cat, set()):
                errors.append(
                    _fmt_violation(
                        "DAG_FORBIDDEN_CATEGORY_DEP",
                        rel,
                        f"({src_cat}/) must not depend on '{raw}' ({dst_cat}/)",
                    )
                )
            if (
                src_cat in forbid_sibling_cats
                and dst_cat == src_cat
                and len(src_parts) >= 3
                and len(dst_parts) >= 2
                and src_parts[1] != dst_parts[1]
            ):
                errors.append(
                    _fmt_violation(
                        "DAG_FORBIDDEN_SIBLING_DEP",
                        rel,
                        f"({src_cat}/{src_parts[1]}/) must not depend on "
                        f"sibling '{raw}' ({dst_cat}/{dst_parts[1]}/)",
                    )
                )

    return bazel_packages, pkg_targets, dynamic_target_pkgs


def _get_kw(call: ast.Call, kw_name: str) -> ast.expr | None:
    for kw in call.keywords:
        if kw.arg == kw_name:
            return kw.value
    return None


def _collect_module_vars(tree: ast.Module) -> dict[str, ast.expr]:
    env: dict[str, ast.expr] = {}
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
        ):
            env[stmt.targets[0].id] = stmt.value
        elif (
            isinstance(stmt, ast.AugAssign)
            and isinstance(stmt.target, ast.Name)
            and isinstance(stmt.op, ast.Add)
            and stmt.target.id in env
        ):
            env[stmt.target.id] = ast.BinOp(
                left=env[stmt.target.id],
                op=ast.Add(),
                right=stmt.value,
            )
    return env


def _resolve_str(
    node: ast.expr | None,
    env: dict[str, ast.expr],
    seen: frozenset[str] = frozenset(),
) -> str | None:
    if node is None:
        return None
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name) and node.id in env and node.id not in seen:
        return _resolve_str(env[node.id], env, seen | {node.id})
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left = _resolve_str(node.left, env, seen)
        right = _resolve_str(node.right, env, seen)
        if left is not None and right is not None:
            return left + right
    return None


def _resolve_bool(
    node: ast.expr | None,
    env: dict[str, ast.expr],
    seen: frozenset[str] = frozenset(),
) -> bool:
    if node is None:
        return False
    if isinstance(node, ast.Constant):
        if isinstance(node.value, bool):
            return node.value
        if isinstance(node.value, int):
            return node.value != 0
        return False
    if isinstance(node, ast.Name) and node.id in env and node.id not in seen:
        return _resolve_bool(env[node.id], env, seen | {node.id})
    return False


def _pattern_covers_main_kotlin(pat: str) -> bool:
    norm = pat.removeprefix("./")
    return (
        "src/main/kotlin" in norm
        or norm == "**"
        or norm.startswith(("**/", "src/**", "src/main/**", "src/*/"))
    )


def _extract_srcs_expr(
    node: ast.expr | None,
    env: dict[str, ast.expr],
    seen: frozenset[str] = frozenset(),
) -> _SrcsInfo:
    if node is None:
        return _SrcsInfo([], [], [], False, False)
    if isinstance(node, ast.Constant):
        if isinstance(node.value, str):
            return _SrcsInfo([node.value], [], [], False, False)
        if node.value is None:
            return _SrcsInfo([], [], [], False, False)
        return _SrcsInfo([], [], [], False, True)
    if isinstance(node, ast.Name):
        if node.id in env and node.id not in seen:
            return _extract_srcs_expr(env[node.id], env, seen | {node.id})
        return _SrcsInfo([], [], [], False, True)
    if isinstance(node, (ast.List, ast.Tuple)):
        strings: list[str] = []
        globs: list[ast.Call] = []
        filtered_globs: list[ast.Call] = []
        has_filtered_main_kt = False
        has_unknown = False
        for elt in node.elts:
            sub = _extract_srcs_expr(elt, env, seen)
            strings.extend(sub.strings)
            globs.extend(sub.globs)
            filtered_globs.extend(sub.filtered_globs)
            has_filtered_main_kt = has_filtered_main_kt or sub.has_filtered_main_kotlin
            has_unknown = has_unknown or sub.has_unknown
        return _SrcsInfo(strings, globs, filtered_globs, has_filtered_main_kt, has_unknown)
    if isinstance(node, ast.ListComp):
        lc_strings: list[str] = []
        lc_globs: list[ast.Call] = []
        lc_filtered_globs: list[ast.Call] = []
        lc_filtered_main_kt = False
        lc_unknown = False
        bound_names: set[str] = set()
        for gen in node.generators:
            for tgt in ast.walk(gen.target):
                if isinstance(tgt, ast.Name):
                    bound_names.add(tgt.id)
            iter_info = _extract_srcs_expr(gen.iter, env, seen)
            lc_strings.extend(iter_info.strings)
            lc_globs.extend(iter_info.globs)
            lc_filtered_globs.extend(iter_info.filtered_globs)
            lc_filtered_main_kt = lc_filtered_main_kt or iter_info.has_filtered_main_kotlin
            lc_unknown = lc_unknown or iter_info.has_unknown
            if gen.ifs:
                lc_filtered_globs.extend(iter_info.globs)
                if iter_info.has_unknown or any(
                    _pattern_covers_main_kotlin(s) for s in iter_info.strings
                ):
                    lc_filtered_main_kt = True
        if not (isinstance(node.elt, ast.Name) and node.elt.id in bound_names):
            elt_info = _extract_srcs_expr(node.elt, env, seen)
            lc_strings.extend(elt_info.strings)
            lc_globs.extend(elt_info.globs)
            lc_filtered_globs.extend(elt_info.filtered_globs)
            lc_filtered_main_kt = lc_filtered_main_kt or elt_info.has_filtered_main_kotlin
            lc_unknown = lc_unknown or elt_info.has_unknown
        return _SrcsInfo(
            lc_strings,
            lc_globs,
            lc_filtered_globs,
            lc_filtered_main_kt,
            lc_unknown,
        )
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left = _extract_srcs_expr(node.left, env, seen)
        right = _extract_srcs_expr(node.right, env, seen)
        return _SrcsInfo(
            [*left.strings, *right.strings],
            [*left.globs, *right.globs],
            [*left.filtered_globs, *right.filtered_globs],
            left.has_filtered_main_kotlin or right.has_filtered_main_kotlin,
            left.has_unknown or right.has_unknown,
        )
    if isinstance(node, ast.IfExp):
        body = _extract_srcs_expr(node.body, env, seen)
        orelse = _extract_srcs_expr(node.orelse, env, seen)
        return _SrcsInfo(
            [*body.strings, *orelse.strings],
            [*body.globs, *orelse.globs],
            [*body.filtered_globs, *orelse.filtered_globs],
            body.has_filtered_main_kotlin or orelse.has_filtered_main_kotlin,
            body.has_unknown or orelse.has_unknown,
        )
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id == "glob":
            inc_node = node.args[0] if node.args else _get_kw(node, "include")
            inc = _extract_srcs_expr(inc_node, env, seen)
            return _SrcsInfo(
                inc.strings,
                [*inc.globs, node],
                inc.filtered_globs,
                inc.has_filtered_main_kotlin,
                inc.has_unknown,
            )
        if node.func.id == "select" and node.args:
            sel_arg: ast.expr = node.args[0]
            sel_seen = seen
            while (
                isinstance(sel_arg, ast.Name) and sel_arg.id in env and sel_arg.id not in sel_seen
            ):
                sel_seen = sel_seen | {sel_arg.id}
                sel_arg = env[sel_arg.id]
            if isinstance(sel_arg, ast.Dict):
                sel_strings: list[str] = []
                sel_globs: list[ast.Call] = []
                sel_filtered_globs: list[ast.Call] = []
                sel_filtered_main_kt = False
                sel_unknown = False
                for val in sel_arg.values:
                    sub = _extract_srcs_expr(val, env, sel_seen)
                    sel_strings.extend(sub.strings)
                    sel_globs.extend(sub.globs)
                    sel_filtered_globs.extend(sub.filtered_globs)
                    sel_filtered_main_kt = sel_filtered_main_kt or sub.has_filtered_main_kotlin
                    sel_unknown = sel_unknown or sub.has_unknown
                return _SrcsInfo(
                    sel_strings,
                    sel_globs,
                    sel_filtered_globs,
                    sel_filtered_main_kt,
                    sel_unknown,
                )
    return _SrcsInfo([], [], [], False, True)


def _has_nonempty_srcs(fn: str, srcs_node: ast.expr | None, info: _SrcsInfo) -> bool:
    if fn == "kt_android_module":
        return True
    if srcs_node is None:
        return False
    return bool(info.strings) or info.has_unknown


def _glob_covers_main_kotlin(glob_call: ast.Call, env: dict[str, ast.expr]) -> bool:
    inc_node = glob_call.args[0] if glob_call.args else _get_kw(glob_call, "include")
    inc_info = _extract_srcs_expr(inc_node, env)
    return inc_info.has_unknown or any(_pattern_covers_main_kotlin(pat) for pat in inc_info.strings)


def _glob_excludes_main_kotlin(glob_call: ast.Call, env: dict[str, ast.expr]) -> bool:
    exclude_node = glob_call.args[1] if len(glob_call.args) >= 2 else _get_kw(glob_call, "exclude")
    if exclude_node is None:
        return False
    exc_info = _extract_srcs_expr(exclude_node, env)
    if not (exc_info.strings or exc_info.has_unknown):
        return False
    if _glob_covers_main_kotlin(glob_call, env):
        return True
    return any(
        "src/main/kotlin" in pat.removeprefix("./")
        or pat.removeprefix("./").startswith("src/main/")
        for pat in exc_info.strings
    )


def _collect_load_aliases(tree: ast.Module) -> dict[str, str]:
    aliases: dict[str, str] = {}
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Expr)
            and isinstance(stmt.value, ast.Call)
            and isinstance(stmt.value.func, ast.Name)
            and stmt.value.func.id == "load"
        ):
            for kw in stmt.value.keywords:
                if (
                    kw.arg
                    and isinstance(kw.value, ast.Constant)
                    and isinstance(kw.value.value, str)
                ):
                    aliases[kw.arg] = kw.value.value
    return aliases


def _resolve_rule_name(
    raw_fn: str,
    aliases: dict[str, str],
    env: dict[str, ast.expr],
) -> str:
    cur = raw_fn
    seen: set[str] = set()
    while cur not in seen:
        seen.add(cur)
        if cur in aliases:
            cur = aliases[cur]
            continue
        rhs = env.get(cur)
        if isinstance(rhs, ast.Name):
            cur = rhs.id
            continue
        break
    return cur


class _NamedCallCollector(ast.NodeVisitor):
    def __init__(self, aliases: dict[str, str], env: dict[str, ast.expr]) -> None:
        self._aliases = aliases
        self._env = env
        self._loop_depth = 0
        self.calls: list[_NamedCall] = []

    def _visit_loop(self, node: ast.AST) -> None:
        self._loop_depth += 1
        self.generic_visit(node)
        self._loop_depth -= 1

    @override
    def visit_For(self, node: ast.For) -> None:
        self._visit_loop(node)

    @override
    def visit_ListComp(self, node: ast.ListComp) -> None:
        self._visit_loop(node)

    @override
    def visit_GeneratorExp(self, node: ast.GeneratorExp) -> None:
        self._visit_loop(node)

    @override
    def visit_SetComp(self, node: ast.SetComp) -> None:
        self._visit_loop(node)

    @override
    def visit_DictComp(self, node: ast.DictComp) -> None:
        self._visit_loop(node)

    @override
    def visit_Call(self, node: ast.Call) -> None:
        if isinstance(node.func, ast.Name):
            fn = _resolve_rule_name(node.func.id, self._aliases, self._env)
            resolved_name = _resolve_str(_get_kw(node, "name"), self._env)
            self.calls.append(
                _NamedCall(
                    fn=fn,
                    name=resolved_name if resolved_name is not None else "<dynamic>",
                    is_dynamic_name=resolved_name is None,
                    in_loop=self._loop_depth > 0,
                    call=node,
                )
            )
        self.generic_visit(node)


def _iter_named_calls(
    tree: ast.Module,
    env: dict[str, ast.expr],
) -> list[_NamedCall]:
    aliases = _collect_load_aliases(tree)
    collector = _NamedCallCollector(aliases, env)
    collector.visit(tree)
    return collector.calls


def _check_pkg_m1_kotlin_jvm(
    rel: str,
    calls: list[_NamedCall],
    env: dict[str, ast.expr],
    errors: list[str],
) -> None:
    kt_android_targets: list[str] = []
    jvm_android_non_test_targets: list[str] = []

    for nc in calls:
        fn, name, call = nc.fn, nc.name, nc.call
        srcs_node = _get_kw(call, "srcs")
        srcs_info = _extract_srcs_expr(srcs_node, env)

        if fn == "kt_android_module" and srcs_node is not None:
            errors.append(
                _fmt_violation(
                    "M1_KT_ANDROID_MODULE_EXPLICIT_SRCS",
                    rel,
                    f"kt_android_module:{name} must not pass 'srcs =' "
                    "(srcs are locked to src/main/kotlin/**/*.kt)",
                )
            )

        if fn in _KT_ANDROID_MODULE_RULES:
            kt_android_targets.append(f"{fn}:{name}")
            if nc.in_loop:
                errors.append(
                    _fmt_violation(
                        "M1_LOOP_INSTANTIATION",
                        rel,
                        f"{fn}:{name} must not be instantiated inside a loop or comprehension",
                    )
                )

        if fn in _JVM_ANDROID_SOURCE_RULES:
            testonly = _resolve_bool(_get_kw(call, "testonly"), env)
            if not testonly and _has_nonempty_srcs(fn, srcs_node, srcs_info):
                jvm_android_non_test_targets.append(f"{fn}:{name}")
                if nc.in_loop and fn not in _KT_ANDROID_MODULE_RULES:
                    errors.append(
                        _fmt_violation(
                            "M1_LOOP_INSTANTIATION",
                            rel,
                            f"{fn}:{name} (non-testonly with srcs) must not be instantiated "
                            "inside a loop or comprehension",
                        )
                    )

        if fn in _KT_GLOB_EXCLUDE_RULES:
            errors.extend(
                _fmt_violation(
                    "M1_MAIN_KOTLIN_GLOB_EXCLUDE",
                    rel,
                    f"{fn}:{name} must not use glob(..., exclude=...) to slice src/main/kotlin",
                )
                for gc in srcs_info.globs
                if _glob_excludes_main_kotlin(gc, env)
            )
            if srcs_info.has_filtered_main_kotlin or any(
                _glob_covers_main_kotlin(gc, env) for gc in srcs_info.filtered_globs
            ):
                errors.append(
                    _fmt_violation(
                        "M1_MAIN_KOTLIN_FILTERED_COMP",
                        rel,
                        f"{fn}:{name} must not use a filtered list comprehension to slice "
                        "src/main/kotlin",
                    )
                )

    if len(kt_android_targets) > 1:
        errors.append(
            _fmt_violation(
                "M1_DUPLICATE_KT_ANDROID",
                rel,
                "at most 1 kt_android_module/kt_android_library/ksp2_kt_android_library "
                f"allowed per directory, found {kt_android_targets}",
            )
        )
    if len(jvm_android_non_test_targets) > 1:
        errors.append(
            _fmt_violation(
                "M1_DUPLICATE_JVM_ANDROID",
                rel,
                "at most 1 non-testonly JVM/Android source module allowed per directory, "
                f"found {jvm_android_non_test_targets}",
            )
        )


def _check_pkg_m2_cross_subdir_srcs(
    pkg: str,
    rel: str,
    calls: list[_NamedCall],
    env: dict[str, ast.expr],
    errors: list[str],
) -> None:
    for nc in calls:
        fn, name, call = nc.fn, nc.name, nc.call
        if fn not in _SOURCE_COMPILING_RULES:
            continue
        srcs_info = _extract_srcs_expr(_get_kw(call, "srcs"), env)
        for raw_src in srcs_info.strings:
            if raw_src.startswith(("//", "@", ":")):
                continue
            norm = raw_src.removeprefix("./")
            if "/" not in norm:
                continue
            if fn == "go_library" and norm.endswith(".pb.go"):
                continue
            if pkg == "contracts/proto" and norm.endswith(".proto"):
                continue
            if fn in ("go_library", "go_binary", "go_test") and norm.endswith(".go"):
                # Subdirectory .go files are strictly forbidden (including under standard roots)
                # by M4 below; avoid reporting a duplicate violation here.
                continue
            top = norm.split("/", 1)[0]
            if top not in _STD_INTERNAL_SRC_ROOTS:
                errors.append(
                    _fmt_violation(
                        "M2_CROSS_SUBDIR_SRC",
                        rel,
                        f"{fn}:{name} references cross-subdirectory source '{raw_src}' "
                        f"(allowed internal roots: {sorted(_STD_INTERNAL_SRC_ROOTS)})",
                    )
                )


def _may_enable_cgo(
    node: ast.expr | None,
    env: dict[str, ast.expr],
    seen: frozenset[str] = frozenset(),
) -> bool:
    if node is None:
        return False
    if isinstance(node, ast.Constant):
        if isinstance(node.value, bool):
            return node.value
        if isinstance(node.value, int):
            return node.value != 0
        return True
    if isinstance(node, ast.Name) and node.id in env and node.id not in seen:
        return _may_enable_cgo(env[node.id], env, seen | {node.id})
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "select"
        and node.args
    ):
        sel_arg = node.args[0]
        sel_seen = seen
        while isinstance(sel_arg, ast.Name) and sel_arg.id in env and sel_arg.id not in sel_seen:
            sel_seen = sel_seen | {sel_arg.id}
            sel_arg = env[sel_arg.id]
        if isinstance(sel_arg, ast.Dict):
            return any(_may_enable_cgo(val, env, sel_seen) for val in sel_arg.values)
    return True


def _is_go_cgo_allowed(pkg: str, rules: dict[str, Any]) -> bool:
    allowed_pkgs: set[str] = set(rules.get("allowed_go_cgo_packages", []))
    allowed_prefixes: list[str] = list(rules.get("allowed_go_cgo_prefixes", []))
    return pkg in allowed_pkgs or any(pkg.startswith(prefix) for prefix in allowed_prefixes)


def _check_pkg_m4_rust_go_python(
    pkg: str,
    rel: str,
    calls: list[_NamedCall],
    env: dict[str, ast.expr],
    errors: list[str],
    rules: dict[str, Any] | None = None,
) -> None:
    rust_crates: dict[str, list[str]] = {}
    go_handwritten_libs: list[str] = []
    py_libs: list[str] = []

    for idx, nc in enumerate(calls):
        fn, name, call = nc.fn, nc.name, nc.call
        if fn in _RUST_LIB_RULES:
            if nc.in_loop:
                errors.append(
                    _fmt_violation(
                        "M4_LOOP_INSTANTIATION",
                        rel,
                        f"{fn}:{name} must not be instantiated inside a loop or comprehension",
                    )
                )
            crate_kw = _get_kw(call, "crate_name")
            if crate_kw is not None:
                resolved_crate = _resolve_str(crate_kw, env)
                crate_key = resolved_crate if resolved_crate is not None else f"<dynamic#{idx}>"
            elif not nc.is_dynamic_name:
                crate_key = name.replace("-", "_")
            else:
                crate_key = f"<dynamic#{idx}>"
            rust_crates.setdefault(crate_key, []).append(f"{fn}:{name}")

        if fn == "go_library":
            srcs_info = _extract_srcs_expr(_get_kw(call, "srcs"), env)
            if srcs_info.has_unknown or any(not s.endswith(".pb.go") for s in srcs_info.strings):
                go_handwritten_libs.append(name)
                if nc.in_loop:
                    errors.append(
                        _fmt_violation(
                            "M4_LOOP_INSTANTIATION",
                            rel,
                            f"go_library:{name} (non-generated) must not be instantiated inside "
                            "a loop or comprehension",
                        )
                    )

        if fn in ("go_library", "go_binary", "go_test"):
            srcs_info = _extract_srcs_expr(_get_kw(call, "srcs"), env)
            for raw_src in srcs_info.strings:
                if raw_src.startswith(("//", "@", ":")):
                    continue
                norm = raw_src.removeprefix("./")
                if (
                    "/" in norm
                    and norm.endswith(".go")
                    and not (fn == "go_library" and norm.endswith(".pb.go"))
                ):
                    errors.append(
                        _fmt_violation(
                            "M4_GO_SUBDIR_SRC",
                            rel,
                            f"{fn}:{name} must not reference subdirectory Go source '{raw_src}'",
                        )
                    )

        if (
            rules is not None
            and fn in ("go_library", "go_test")
            and _may_enable_cgo(_get_kw(call, "cgo"), env)
            and not _is_go_cgo_allowed(pkg, rules)
        ):
            errors.append(
                _fmt_violation(
                    "M4_GO_CGO_FORBIDDEN",
                    rel,
                    f"{fn}:{name} must not enable cgo=True outside framework/foundation/go/ "
                    "and explicit FFI/Binder bridges; move OS/NDK cgo wrappers to "
                    "framework/foundation/go/",
                )
            )

        if fn == "py_library":
            py_libs.append(name)
            if nc.in_loop:
                errors.append(
                    _fmt_violation(
                        "M4_LOOP_INSTANTIATION",
                        rel,
                        f"py_library:{name} must not be instantiated inside a loop or "
                        "comprehension",
                    )
                )

    if len(rust_crates) > 1:
        summary = ", ".join(f"{crate}={targets}" for crate, targets in sorted(rust_crates.items()))
        errors.append(
            _fmt_violation(
                "M4_MULTIPLE_RUST_CRATES",
                rel,
                f"Rust library targets in one directory must share a single crate_name, "
                f"found {summary}",
            )
        )
    if len(go_handwritten_libs) > 1:
        errors.append(
            _fmt_violation(
                "M4_MULTIPLE_GO_LIBRARIES",
                rel,
                f"at most 1 non-generated go_library allowed per directory, "
                f"found {go_handwritten_libs}",
            )
        )
    if len(py_libs) > 1:
        errors.append(
            _fmt_violation(
                "M4_MULTIPLE_PY_LIBRARIES",
                rel,
                f"at most 1 py_library allowed per directory, found {py_libs}",
            )
        )


def _is_ide_indexed_pkg(calls: list[_NamedCall], env: dict[str, ast.expr]) -> bool:
    for nc in calls:
        fn, call = nc.fn, nc.call
        if fn not in _IDE_ALWAYS_RULES and fn not in _IDE_SRCS_RULES:
            continue
        tags_info = _extract_srcs_expr(_get_kw(call, "tags"), env)
        if any(tag in _IDE_SKIP_TAGS for tag in tags_info.strings):
            continue
        if fn in _IDE_ALWAYS_RULES:
            return True
        srcs_node = _get_kw(call, "srcs")
        srcs_info = _extract_srcs_expr(srcs_node, env)
        if _has_nonempty_srcs(fn, srcs_node, srcs_info):
            return True
    return False


def to_gradle_path(pkg: str, app_package: str = "app/base") -> str:
    """Matches BazelIdeSync.toGradlePath: nested `:app:base` for the app, flat single-level otherwise."""
    segments = [s for s in pkg.split("/") if s and s != "kotlin"]
    if pkg == app_package:
        return ":" + ":".join(segments)
    return ":" + "-".join(segments)


def _check_m3_gradle_ide_sync(
    ide_pkgs: list[str],
    errors: list[str],
) -> None:
    seen_gradle_paths: dict[str, str] = {}
    for pkg in sorted(ide_pkgs):
        if not pkg:
            continue
        gradle_path = to_gradle_path(pkg)
        prev = seen_gradle_paths.get(gradle_path)
        if prev is not None:
            errors.append(
                _fmt_violation(
                    "M3_DUPLICATE_GRADLE_PATH",
                    gradle_path,
                    f"duplicate Gradle path mapped from '{prev}' and '{pkg}'",
                )
            )
        else:
            seen_gradle_paths[gradle_path] = pkg


def _check_module_boundaries(
    all_dirs: set[str],
    bazel_packages: set[str],
    build_trees: dict[str, tuple[str, ast.Module]],
    errors: list[str],
    rules: dict[str, Any] | None = None,
) -> None:
    # M2 (container vs leaf): no package may own both src/main/kotlin/ and child Bazel packages.
    for pkg in sorted(bazel_packages):
        kt_src_dir = f"{pkg}/src/main/kotlin" if pkg else "src/main/kotlin"
        if kt_src_dir not in all_dirs:
            continue
        children = sorted(
            bp for bp in bazel_packages if bp and (bp.startswith(pkg + "/") if pkg else True)
        )
        if children:
            errors.append(
                _fmt_violation(
                    "M2_MIXED_SRC_AND_CHILD_PKG",
                    pkg or ".",
                    f"mixes '{kt_src_dir}/' with child Bazel package(s) {children}; "
                    "separate container and leaf modules",
                )
            )

    ide_pkgs: list[str] = []
    for pkg, (rel, tree) in sorted(build_trees.items()):
        env = _collect_module_vars(tree)
        calls = _iter_named_calls(tree, env)
        _check_pkg_m1_kotlin_jvm(rel, calls, env, errors)
        _check_pkg_m2_cross_subdir_srcs(pkg, rel, calls, env, errors)
        _check_pkg_m4_rust_go_python(pkg, rel, calls, env, errors, rules)
        if pkg and _is_ide_indexed_pkg(calls, env):
            ide_pkgs.append(pkg)

    _check_m3_gradle_ide_sync(ide_pkgs, errors)


class _PyBazelLabelVisitor(ast.NodeVisitor):
    """Collects standalone Bazel label strings while skipping f-string fragments."""

    def __init__(self) -> None:
        self.labels: list[str] = []

    @override
    def visit_JoinedStr(self, node: ast.JoinedStr) -> None:
        # Inspect static package prefix before dynamic substitutions.
        if node.values and isinstance(node.values[0], ast.Constant):
            head = node.values[0].value
            if isinstance(head, str) and head.startswith("//"):
                if ":" in head:
                    self.labels.append(head.split(":", 1)[0] + ":*")
                elif head.endswith("/") and len(head) > 2:
                    self.labels.append(head + "...")

    @override
    def visit_Constant(self, node: ast.Constant) -> None:
        # Ignore bare "//" separators or URL-like paths without a target or wildcard.
        if (
            isinstance(node.value, str)
            and _LABEL_RE.match(node.value)
            and (":" in node.value or node.value.endswith("/..."))
        ):
            self.labels.append(node.value)


def _check_py_target_refs(
    py_target_srcs: list[str],
    bazel_packages: set[str],
    pkg_targets: dict[str, set[str]],
    dynamic_target_pkgs: set[str],
    errors: list[str],
) -> None:
    for py_path_str in sorted(py_target_srcs):
        py_path = Path(py_path_str)
        if py_path.suffix != ".py":
            continue
        tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=py_path_str)
        visitor = _PyBazelLabelVisitor()
        visitor.visit(tree)
        for label in visitor.labels:
            body = label[2:]
            pkg_part, sep, target_part = body.partition(":")
            wildcard = pkg_part.endswith("/...")
            if wildcard:
                pkg_part = pkg_part[:-4]
            if pkg_part == "...":
                continue
            if wildcard:
                exists = pkg_part in bazel_packages or any(
                    bp.startswith(pkg_part + "/") for bp in bazel_packages if pkg_part
                )
            else:
                exists = pkg_part in bazel_packages
            if not exists:
                errors.append(
                    _fmt_violation(
                        "PY_STALE_TARGET_PKG",
                        py_path_str,
                        f"stale Bazel target '{label}': package '//{pkg_part}' does not exist",
                    )
                )
                continue
            if (
                sep
                and target_part
                and target_part not in ("*", "all")
                and pkg_part not in dynamic_target_pkgs
                and target_part not in pkg_targets.get(pkg_part, set())
            ):
                errors.append(
                    _fmt_violation(
                        "PY_STALE_TARGET",
                        py_path_str,
                        f"stale Bazel target '{label}': target ':{target_part}' not declared "
                        f"in '//{pkg_part}'",
                    )
                )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Validate repository layout invariants.")
    parser.add_argument("--rules", required=True)
    parser.add_argument("--layout-manifest", required=True)
    parser.add_argument("--starlark-manifest", required=True)
    parser.add_argument("--extra-manifest", required=True)
    parser.add_argument("--prod-manifest", required=True)
    parser.add_argument("--py-target-srcs", nargs="*", default=[])
    args = parser.parse_args(argv)

    rules: dict[str, Any] = _load_json(Path(args.rules))
    layout: dict[str, Any] = _load_json(Path(args.layout_manifest))
    starlark_manifest: dict[str, str] = _load_json(Path(args.starlark_manifest))
    extra_manifest: dict[str, str] = _load_json(Path(args.extra_manifest))
    prod_manifest: dict[str, str] = _load_json(Path(args.prod_manifest))

    starlark_repo_dir = Path(args.starlark_manifest).parent
    extra_repo_dir = Path(args.extra_manifest).parent
    prod_repo_dir = Path(args.prod_manifest).parent

    top_dirs: list[str] = layout["top_dirs"]
    all_dirs: list[str] = layout["dirs"]
    all_files: list[str] = layout["files"]
    symlink_targets: dict[str, str] = layout.get("symlink_targets", {})

    errors: list[str] = []
    all_dirs_set = set(all_dirs)
    build_trees: dict[str, tuple[str, ast.Module]] = {}
    _check_top_and_lang_dirs(rules, top_dirs, all_dirs, errors)
    _check_source_placement(rules, all_files, errors)
    _check_docs_and_agents(
        rules, all_dirs_set, all_files, symlink_targets, extra_manifest, extra_repo_dir, errors
    )
    bazel_packages, pkg_targets, dynamic_target_pkgs = _check_starlark_dag_and_docs_refs(
        rules, starlark_manifest, starlark_repo_dir, errors, build_trees
    )
    _check_module_boundaries(all_dirs_set, bazel_packages, build_trees, errors, rules)
    host_test_intrusion_gate.check_host_test_prod_intrusion(prod_manifest, prod_repo_dir, errors)
    _check_py_target_refs(
        args.py_target_srcs, bazel_packages, pkg_targets, dynamic_target_pkgs, errors
    )

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        print(f"\nrepo_layout_test failed with {len(errors)} violation(s).", file=sys.stderr)
        return 1

    print(
        f"repo_layout_test passed: {len(top_dirs)} top dirs, {len(all_dirs)} dirs, "
        f"{len(all_files)} files, {len(starlark_manifest)} Starlark files, "
        f"{len(prod_manifest)} prod source files, {len(bazel_packages)} Bazel packages."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
