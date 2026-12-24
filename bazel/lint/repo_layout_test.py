#!/usr/bin/env python3
"""Repository layout, docs purity, AGENTS bijection, and acyclic DAG lint gate."""

from __future__ import annotations

import argparse
import ast
import json
import re
import sys
from pathlib import Path
from typing import Any, override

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


def _load_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _check_top_and_lang_dirs(
    rules: dict[str, Any],
    top_dirs: list[str],
    all_dirs: list[str],
    errors: list[str],
) -> None:
    allowed_top = set(rules["allowed_top_dirs"])
    errors.extend(
        f"disallowed top-level directory '{d}/' (allowed: {sorted(allowed_top)})"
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
                f"directory '{d}/' must use a canonical language name ({sorted(canonical)})"
            )
        if cat in req_l2 and len(parts) == 3 and parts[2] not in canonical:
            errors.append(
                f"directory '{d}/' must use a canonical language name ({sorted(canonical)})"
            )
        parent = "/".join(parts[:-1])
        if parent in fixed_children and parts[-1] not in fixed_children[parent]:
            errors.append(
                f"directory '{d}/' is not allowed under '{parent}/' "
                f"(allowed: {sorted(fixed_children[parent])})"
            )

    for mod, children in sorted(module_children.items()):
        lang_dirs = sorted(children & code_langs)
        if "src" in children and lang_dirs:
            errors.append(
                f"module '{mod}/' mixes 'src/' with language subdirectory(ies) {lang_dirs}; "
                "use canonical language subdirectories or separate single-language modules"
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
                f"Kotlin source '{rel}' must live under src/{{main,test,androidTest}}/kotlin/"
            )

        parts = rel.split("/")
        if len(parts) >= 3 and parts[0] in governed:
            # Check module-level language bucket (depth 1 for devtools, depth 2 for runtime/framework/etc.)
            for idx in (1, 2):
                if idx < len(parts) - 1 and parts[idx] in forbidden_exts:
                    if p.suffix in forbidden_exts[parts[idx]]:
                        errors.append(
                            f"cross-language file '{rel}' is forbidden inside '{parts[idx]}/'"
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
                errors.append(f"docs tree must not contain Bazel build files: '{rel}'")

    # 1. Verify AGENTS.md <-> CLAUDE.md bijection and root AGENTS.md index bijection.
    agents_name: str = rules["agents_filename"]
    symlink_name: str = rules["agents_symlink_filename"]
    file_set = set(all_files)

    agents_files = sorted(f for f in all_files if Path(f).name == agents_name)
    symlink_files = sorted(f for f in all_files if Path(f).name == symlink_name)

    for af in agents_files:
        sibling = str(Path(af).parent / symlink_name) if "/" in af else symlink_name
        if sibling not in file_set:
            errors.append(f"'{af}' is missing sibling symlink '{sibling}'")
    for sf in symlink_files:
        sibling = str(Path(sf).parent / agents_name) if "/" in sf else agents_name
        if sibling not in file_set:
            errors.append(f"'{sf}' has no matching '{sibling}'")
        if sf not in symlink_targets:
            errors.append(f"'{sf}' is missing symlink target metadata")
        else:
            target = symlink_targets[sf]
            if not target:
                errors.append(f"'{sf}' is a dangling symlink (expected '{agents_name}')")
            elif target != sibling:
                errors.append(f"'{sf}' must be a symlink pointing to '{sibling}', got '{target}'")

    rel_to_staged = {rel: extra_repo_dir / staged for staged, rel in extra_manifest.items()}
    root_agents_path = rel_to_staged.get(agents_name)
    if root_agents_path is None:
        errors.append(f"root '{agents_name}' was not staged in extra_manifest")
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
            f"'{missing}' is missing from root {agents_name} module rules table"
            for missing in sorted(actual_sub_agents - indexed_agents)
        )
        errors.extend(
            f"root {agents_name} indexes non-existent module rules file '{stale}'"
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
            errors.append(f"subsystem doc '{doc_rel}' missing from extra_manifest")
            continue
        lines = staged_path.read_text(encoding="utf-8").splitlines()
        header_line = next((ln for ln in lines[:12] if marker in ln), None)
        if header_line is None:
            errors.append(f"subsystem doc '{doc_rel}' is missing a '{marker}' header")
            continue
        code_paths = _BACKTICK_RE.findall(header_line.split(marker, 1)[1])
        if not code_paths:
            errors.append(f"subsystem doc '{doc_rel}' '{marker}' lists no code paths")
            continue
        for cp in code_paths:
            norm = cp.rstrip("/")
            if norm not in all_dirs and norm not in file_set:
                errors.append(f"subsystem doc '{doc_rel}' references non-existent code path '{cp}'")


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
            pkg = str(p.parent) if str(p.parent) != "." else ""
            bazel_packages.add(pkg)
            targets, has_dynamic = _collect_pkg_targets(tree)
            pkg_targets[pkg] = targets
            if has_dynamic:
                dynamic_target_pkgs.add(pkg)

        # Check all string literals for forbidden //docs references.
        errors.extend(
            f"Starlark file '{rel}' must not reference docs target '{node.value}'"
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
                    f"DAG violation: '{rel}' ({src_cat}/) must not depend on '{raw}' ({dst_cat}/)"
                )
            if (
                src_cat in forbid_sibling_cats
                and dst_cat == src_cat
                and len(src_parts) >= 3
                and len(dst_parts) >= 2
                and src_parts[1] != dst_parts[1]
            ):
                errors.append(
                    f"DAG violation: '{rel}' ({src_cat}/{src_parts[1]}/) must not depend on "
                    f"sibling '{raw}' ({dst_cat}/{dst_parts[1]}/)"
                )

    return bazel_packages, pkg_targets, dynamic_target_pkgs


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
                    f"stale Bazel target '{label}' in '{py_path_str}': package '//{pkg_part}' does not exist"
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
                    f"stale Bazel target '{label}' in '{py_path_str}': "
                    f"target ':{target_part}' not declared in '//{pkg_part}'"
                )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Validate repository layout invariants.")
    parser.add_argument("--rules", required=True)
    parser.add_argument("--layout-manifest", required=True)
    parser.add_argument("--starlark-manifest", required=True)
    parser.add_argument("--extra-manifest", required=True)
    parser.add_argument("--py-target-srcs", nargs="*", default=[])
    args = parser.parse_args(argv)

    rules: dict[str, Any] = _load_json(Path(args.rules))
    layout: dict[str, Any] = _load_json(Path(args.layout_manifest))
    starlark_manifest: dict[str, str] = _load_json(Path(args.starlark_manifest))
    extra_manifest: dict[str, str] = _load_json(Path(args.extra_manifest))

    starlark_repo_dir = Path(args.starlark_manifest).parent
    extra_repo_dir = Path(args.extra_manifest).parent

    top_dirs: list[str] = layout["top_dirs"]
    all_dirs: list[str] = layout["dirs"]
    all_files: list[str] = layout["files"]
    symlink_targets: dict[str, str] = layout.get("symlink_targets", {})

    errors: list[str] = []
    _check_top_and_lang_dirs(rules, top_dirs, all_dirs, errors)
    _check_source_placement(rules, all_files, errors)
    _check_docs_and_agents(
        rules, set(all_dirs), all_files, symlink_targets, extra_manifest, extra_repo_dir, errors
    )
    bazel_packages, pkg_targets, dynamic_target_pkgs = _check_starlark_dag_and_docs_refs(
        rules, starlark_manifest, starlark_repo_dir, errors
    )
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
        f"{len(bazel_packages)} Bazel packages."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
