#!/usr/bin/env python3
"""Zero-dependency AST code-quality linter for handwritten Python files.

Catches dead code and quality bugs missed by mypy:
- unused-import: imported symbol never referenced in the module
- unreachable-code: statements following return/raise/break/continue
- duplicate-dict-key: duplicate literal keys in a dict literal
- mutable-default-arg: list/dict/set literal as a function default value
- bare-except: bare `except:` handler
- redundant-else: `else:` block following an `if` branch that always exits
- self-assign: redundant `x = x` assignment
- duplicate-branch: identical `if` and `else` bodies
"""

from __future__ import annotations

import ast
import sys
from pathlib import Path

_TERMINATORS = (ast.Return, ast.Raise, ast.Break, ast.Continue)


def _always_terminates(stmts: list[ast.stmt]) -> bool:
    for stmt in stmts:
        if isinstance(stmt, _TERMINATORS):
            return True
        if isinstance(stmt, ast.If) and stmt.orelse:
            if _always_terminates(stmt.body) and _always_terminates(stmt.orelse):
                return True
    return False


class _QualityVisitor(ast.NodeVisitor):
    def __init__(self, path: str, source_lines: list[str]) -> None:
        self.path = path
        self.source_lines = source_lines
        self.issues: list[str] = []
        self._imported: dict[str, tuple[int, str]] = {}
        self._used_names: set[str] = set()
        self._all_names: set[str] = set()
        self._is_init = Path(path).name == "__init__.py"
        self._elif_nodes: set[int] = set()

    def _suppressed(self, lineno: int, code: str) -> bool:
        if 1 <= lineno <= len(self.source_lines):
            line = self.source_lines[lineno - 1]
            if "# noqa" in line:
                idx = line.index("# noqa")
                rest = line[idx + 6 :].strip()
                if not rest or (rest.startswith(":") and code in rest):
                    return True
        return False

    def _report(self, lineno: int, code: str, message: str) -> None:
        if not self._suppressed(lineno, code):
            self.issues.append(f"{self.path}:{lineno}: [{code}] {message}")

    def _check_block(self, stmts: list[ast.stmt]) -> None:
        terminated = False
        for stmt in stmts:
            if terminated:
                self._report(stmt.lineno, "unreachable-code", "unreachable statement")
                break
            if isinstance(stmt, _TERMINATORS):
                terminated = True

    def visit_Module(self, node: ast.Module) -> None:
        self._check_block(node.body)
        self.generic_visit(node)
        if not self._is_init:
            for alias, (lineno, full_name) in sorted(
                self._imported.items(), key=lambda kv: kv[1][0]
            ):
                if alias not in self._used_names and alias not in self._all_names:
                    self._report(lineno, "unused-import", f"unused import `{full_name}`")

    def visit_Import(self, node: ast.Import) -> None:
        for alias in node.names:
            bound = alias.asname or alias.name.split(".", 1)[0]
            if bound != "_":
                self._imported[bound] = (node.lineno, alias.name)

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        if node.module == "__future__":
            return
        for alias in node.names:
            if alias.name == "*":
                continue
            bound = alias.asname or alias.name
            if bound != "_":
                full = f"{node.module}.{alias.name}" if node.module else alias.name
                self._imported[bound] = (node.lineno, full)

    def visit_Name(self, node: ast.Name) -> None:
        if isinstance(node.ctx, ast.Load):
            self._used_names.add(node.id)
        self.generic_visit(node)

    def visit_Constant(self, node: ast.Constant) -> None:
        if isinstance(node.value, str) and node.value.isidentifier():
            self._used_names.add(node.value)

    def visit_Assign(self, node: ast.Assign) -> None:
        if (
            len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and node.targets[0].id == "__all__"
            and isinstance(node.value, (ast.List, ast.Tuple))
        ):
            for elt in node.value.elts:
                if isinstance(elt, ast.Constant) and isinstance(elt.value, str):
                    self._all_names.add(elt.value)
        if (
            len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and isinstance(node.value, ast.Name)
            and node.targets[0].id == node.value.id
        ):
            self._report(
                node.lineno,
                "self-assign",
                f"redundant self-assignment `{node.value.id} = {node.value.id}`",
            )
        self.generic_visit(node)

    def _visit_func(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
        self._check_block(node.body)
        for default in list(node.args.defaults) + [
            d for d in node.args.kw_defaults if d is not None
        ]:
            if isinstance(default, (ast.List, ast.Dict, ast.Set)):
                self._report(
                    default.lineno,
                    "mutable-default-arg",
                    f"mutable default argument in `{node.name}`",
                )
        self.generic_visit(node)

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._visit_func(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._visit_func(node)

    def visit_If(self, node: ast.If) -> None:
        self._check_block(node.body)
        if node.orelse:
            self._check_block(node.orelse)
            is_elif_chain = len(node.orelse) == 1 and isinstance(node.orelse[0], ast.If)
            if is_elif_chain:
                self._elif_nodes.add(id(node.orelse[0]))
            if (
                not is_elif_chain
                and id(node) not in self._elif_nodes
                and _always_terminates(node.body)
            ):
                self._report(
                    node.orelse[0].lineno,
                    "redundant-else",
                    "unnecessary `else` after branch that always exits",
                )
            if [ast.dump(s) for s in node.body] == [ast.dump(s) for s in node.orelse]:
                self._report(
                    node.lineno,
                    "duplicate-branch",
                    "`if` and `else` branches have identical bodies",
                )
        self.generic_visit(node)

    def visit_For(self, node: ast.For) -> None:
        self._check_block(node.body)
        if node.orelse:
            self._check_block(node.orelse)
        self.generic_visit(node)

    def visit_AsyncFor(self, node: ast.AsyncFor) -> None:
        self._check_block(node.body)
        if node.orelse:
            self._check_block(node.orelse)
        self.generic_visit(node)

    def visit_While(self, node: ast.While) -> None:
        self._check_block(node.body)
        if node.orelse:
            self._check_block(node.orelse)
        self.generic_visit(node)

    def visit_With(self, node: ast.With) -> None:
        self._check_block(node.body)
        self.generic_visit(node)

    def visit_AsyncWith(self, node: ast.AsyncWith) -> None:
        self._check_block(node.body)
        self.generic_visit(node)

    def visit_Try(self, node: ast.Try) -> None:
        self._check_block(node.body)
        for handler in node.handlers:
            if handler.type is None:
                self._report(
                    handler.lineno,
                    "bare-except",
                    "bare `except:` catches BaseException; specify exception type",
                )
            self._check_block(handler.body)
        if node.orelse:
            self._check_block(node.orelse)
        if node.finalbody:
            self._check_block(node.finalbody)
        self.generic_visit(node)

    def visit_Dict(self, node: ast.Dict) -> None:
        seen: set[tuple[type, object]] = set()
        for key in node.keys:
            if isinstance(key, ast.Constant):
                marker = (type(key.value), key.value)
                if marker in seen:
                    self._report(
                        key.lineno, "duplicate-dict-key", f"duplicate dict key {key.value!r}"
                    )
                seen.add(marker)
        self.generic_visit(node)


def lint_file(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    tree = ast.parse(text, filename=str(path))
    visitor = _QualityVisitor(str(path), text.splitlines())
    visitor.visit(tree)
    return visitor.issues


def main(argv: list[str]) -> int:
    issues: list[str] = []
    for raw in argv:
        issues.extend(lint_file(Path(raw)))
    for issue in issues:
        print(issue, file=sys.stderr)
    if issues:
        print(f"py_lint: {len(issues)} issue(s) found", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
