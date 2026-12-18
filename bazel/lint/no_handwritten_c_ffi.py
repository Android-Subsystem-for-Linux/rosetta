#!/usr/bin/env python3
"""Lint gate banning hand-written Rust `extern "C" { ... }` C/C++ FFI blocks.

Hand-written C/C++ FFI declarations drift from upstream/local headers over time
and must be generated with `bindgen` or `cxx`.

Two narrow categories are excluded by design:
1. Internal assembly symbols defined in `global_asm!` within the same crate
   (verified symbol-by-symbol; any undeclared symbol still fails the gate).
2. Explicit `--allow-file=<path>` exemptions passed from Bazel for minimal
   bootstrap/allocator shims where adding `bindgen` is counterproductive.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import NamedTuple


class Token(NamedTuple):
    kind: str  # "IDENT" | "STRING" | "PUNCT"
    text: str
    line: int


_ASM_LABEL_RE = re.compile(r"(?:^|[;\n])\s*([A-Za-z_][A-Za-z0-9_]*)\s*:")
_ASM_GLOBAL_RE = re.compile(r"(?:\.globl|\.global)\s+([A-Za-z_][A-Za-z0-9_]*)")


def _tokenize_rust(source: str) -> list[Token]:
    """Tokenizes Rust source while skipping line/nested-block comments."""
    tokens: list[Token] = []
    n = len(source)
    i = 0
    line = 1

    while i < n:
        ch = source[i]

        if ch == "\n":
            line += 1
            i += 1
            continue
        if ch.isspace():
            i += 1
            continue

        # Line comment.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            end = source.find("\n", i + 2)
            if end == -1:
                break
            i = end
            continue

        # Nested block comment.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if source[i] == "\n":
                    line += 1
                    i += 1
                elif source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue

        # Raw strings: r"...", r#"..."#, br"...", cr#"...".
        raw_prefix = 0
        if ch == "r":
            raw_prefix = 1
        elif ch in ("b", "c") and i + 1 < n and source[i + 1] == "r":
            raw_prefix = 2
        if raw_prefix:
            j = i + raw_prefix
            while j < n and source[j] == "#":
                j += 1
            if j < n and source[j] == '"':
                hashes = j - (i + raw_prefix)
                start_line = line
                content_start = j + 1
                closing = '"' + ("#" * hashes)
                end = source.find(closing, content_start)
                if end == -1:
                    end = n
                content = source[content_start:end]
                line += content.count("\n")
                tokens.append(Token("STRING", content, start_line))
                i = min(end + len(closing), n)
                continue

        # Normal / byte / C string literals: "...", b"...", c"...".
        str_prefix = 0
        if ch == '"':
            str_prefix = 0
        elif ch in ("b", "c") and i + 1 < n and source[i + 1] == '"':
            str_prefix = 1
        else:
            str_prefix = -1
        if str_prefix >= 0:
            start_line = line
            i += str_prefix + 1
            chars: list[str] = []
            while i < n:
                c = source[i]
                if c == "\\":
                    if i + 1 < n:
                        nxt = source[i + 1]
                        if nxt == "\n":
                            line += 1
                        elif nxt == "n":
                            chars.append("\n")
                        elif nxt == "t":
                            chars.append("\t")
                        else:
                            chars.append(nxt)
                        i += 2
                        continue
                if c == '"':
                    i += 1
                    break
                if c == "\n":
                    line += 1
                chars.append(c)
                i += 1
            tokens.append(Token("STRING", "".join(chars), start_line))
            continue

        # Char / byte-char literals (avoid confusing lifetimes like `'a`).
        if ch == "'" or (ch == "b" and i + 1 < n and source[i + 1] == "'"):
            q = i + (1 if ch == "b" else 0)
            if q + 2 < n and source[q + 1] == "\\" and source[q + 2] != "\n":
                end_q = source.find("'", q + 3)
                if end_q != -1 and end_q - q <= 12 and "\n" not in source[q:end_q]:
                    i = end_q + 1
                    continue
            elif (
                q + 2 < n
                and source[q + 1] != "'"
                and source[q + 1] != "\n"
                and source[q + 2] == "'"
            ):
                i = q + 3
                continue

        # Identifiers.
        if ch.isalpha() or ch == "_":
            j = i + 1
            while j < n and (source[j].isalnum() or source[j] == "_"):
                j += 1
            tokens.append(Token("IDENT", source[i:j], line))
            i = j
            continue

        tokens.append(Token("PUNCT", ch, line))
        i += 1

    return tokens


def _crate_key(path: str) -> str:
    """Groups source files by crate root (`<crate>/src/...`)."""
    normalized = path.replace("\\", "/")
    marker = "/src/"
    idx = normalized.find(marker)
    if idx != -1:
        return normalized[:idx]
    return str(Path(normalized).parent)


def _collect_global_asm_symbols(tokens: list[Token], source_path: Path) -> set[str]:
    """Collects assembly label/global symbols defined inside `global_asm!(...)`."""
    symbols: set[str] = set()
    n = len(tokens)
    i = 0
    while i < n:
        if (
            tokens[i].kind == "IDENT"
            and tokens[i].text == "global_asm"
            and i + 2 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "!"
            and tokens[i + 2].kind == "PUNCT"
            and tokens[i + 2].text in ("(", "{", "[")
        ):
            open_ch = tokens[i + 2].text
            close_ch = {"(": ")", "{": "}", "[": "]"}[open_ch]
            depth = 1
            j = i + 3
            while j < n and depth > 0:
                tok = tokens[j]
                if (
                    tok.kind == "IDENT"
                    and tok.text == "include_str"
                    and j + 3 < n
                    and tokens[j + 1].text == "!"
                    and tokens[j + 2].text == "("
                    and tokens[j + 3].kind == "STRING"
                ):
                    inc_path = source_path.parent / tokens[j + 3].text
                    if inc_path.is_file():
                        asm_text = inc_path.read_text(encoding="utf-8")
                        symbols.update(_ASM_LABEL_RE.findall(asm_text))
                        symbols.update(_ASM_GLOBAL_RE.findall(asm_text))
                    j += 5 if j + 4 < n and tokens[j + 4].text == ")" else 4
                    continue
                if tok.kind == "PUNCT":
                    if tok.text == open_ch:
                        depth += 1
                    elif tok.text == close_ch:
                        depth -= 1
                elif tok.kind == "STRING":
                    symbols.update(_ASM_LABEL_RE.findall(tok.text))
                    symbols.update(_ASM_GLOBAL_RE.findall(tok.text))
                j += 1
            i = j
            continue
        i += 1
    return symbols


def _extract_extern_block_symbols(block_tokens: list[Token]) -> list[str]:
    """Extracts declared `fn` / `static` symbols (honoring `#[link_name = ...]`)."""
    symbols: list[str] = []
    n = len(block_tokens)
    i = 0
    pending_link_name: str | None = None

    while i < n:
        tok = block_tokens[i]
        # Detect `#[link_name = "..."]`.
        if (
            tok.kind == "PUNCT"
            and tok.text == "#"
            and i + 1 < n
            and block_tokens[i + 1].text == "["
        ):
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if block_tokens[j].kind == "PUNCT":
                    if block_tokens[j].text == "[":
                        depth += 1
                    elif block_tokens[j].text == "]":
                        depth -= 1
                elif (
                    block_tokens[j].kind == "IDENT"
                    and block_tokens[j].text == "link_name"
                    and j + 2 < n
                    and block_tokens[j + 1].text == "="
                    and block_tokens[j + 2].kind == "STRING"
                ):
                    pending_link_name = block_tokens[j + 2].text
                j += 1
            i = j
            continue

        if (
            tok.kind == "IDENT"
            and tok.text == "fn"
            and i + 1 < n
            and block_tokens[i + 1].kind == "IDENT"
        ):
            symbols.append(pending_link_name or block_tokens[i + 1].text)
            pending_link_name = None
            # Advance past declaration terminator `;`.
            j = i + 2
            while j < n and not (block_tokens[j].kind == "PUNCT" and block_tokens[j].text == ";"):
                j += 1
            i = j + 1
            continue

        if tok.kind == "IDENT" and tok.text == "static":
            j = i + 1
            if j < n and block_tokens[j].kind == "IDENT" and block_tokens[j].text == "mut":
                j += 1
            if j < n and block_tokens[j].kind == "IDENT":
                symbols.append(pending_link_name or block_tokens[j].text)
                pending_link_name = None
                while j < n and not (
                    block_tokens[j].kind == "PUNCT" and block_tokens[j].text == ";"
                ):
                    j += 1
                i = j + 1
                continue

        i += 1

    return symbols


def _find_extern_blocks(tokens: list[Token]) -> list[tuple[int, str, list[str]]]:
    """Returns `(line, abi, symbols)` for every `extern [\"<abi>\"] { ... }` block."""
    blocks: list[tuple[int, str, list[str]]] = []
    n = len(tokens)
    i = 0
    while i < n:
        if tokens[i].kind == "IDENT" and tokens[i].text == "extern":
            abi: str | None = None
            body_start = -1
            if (
                i + 2 < n
                and tokens[i + 1].kind == "STRING"
                and tokens[i + 2].kind == "PUNCT"
                and tokens[i + 2].text == "{"
            ):
                abi = tokens[i + 1].text
                body_start = i + 3
            elif i + 1 < n and tokens[i + 1].kind == "PUNCT" and tokens[i + 1].text == "{":
                # Omitting the ABI string in Rust defaults to "C".
                abi = "C"
                body_start = i + 2

            if abi is not None:
                start_line = tokens[i].line
                depth = 1
                j = body_start
                while j < n and depth > 0:
                    if tokens[j].kind == "PUNCT":
                        if tokens[j].text == "{":
                            depth += 1
                        elif tokens[j].text == "}":
                            depth -= 1
                    j += 1
                body = tokens[body_start : j - 1]
                blocks.append((start_line, abi, _extract_extern_block_symbols(body)))
                i = j
                continue
        i += 1
    return blocks


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Reject hand-written Rust C FFI extern blocks.")
    parser.add_argument(
        "--allow-file",
        action="append",
        default=[],
        help="Explicitly exempted repo-relative Rust source path.",
    )
    parser.add_argument("files", nargs="+", help="Rust source files to check.")
    args = parser.parse_args(argv)

    allowed = {p.replace("\\", "/").lstrip("./") for p in args.allow_file}

    tokenized: list[tuple[str, list[Token]]] = []
    asm_by_crate: dict[str, set[str]] = {}
    for raw_path in args.files:
        norm = raw_path.replace("\\", "/").lstrip("./")
        source_path = Path(raw_path)
        source = source_path.read_text(encoding="utf-8")
        tokens = _tokenize_rust(source)
        tokenized.append((norm, tokens))
        asm_syms = _collect_global_asm_symbols(tokens, source_path)
        if asm_syms:
            asm_by_crate.setdefault(_crate_key(norm), set()).update(asm_syms)

    violations: list[str] = []
    for norm, tokens in tokenized:
        if norm in allowed:
            continue
        crate_asm = asm_by_crate.get(_crate_key(norm), set())
        for line, abi, symbols in _find_extern_blocks(tokens):
            if abi in ("Rust", "C++"):
                continue
            non_asm = [s for s in symbols if s not in crate_asm]
            if not symbols or non_asm:
                detail = ", ".join(non_asm[:8]) if non_asm else "<empty block>"
                if len(non_asm) > 8:
                    detail += f", ... (+{len(non_asm) - 8} more)"
                violations.append(
                    f'{norm}:{line}: hand-written `extern "{abi}" {{ ... }}` for C/external '
                    f"symbols ({detail}); generate bindings with `bindgen` or `cxx` instead"
                )

    if violations:
        print("Found prohibited hand-written Rust C FFI blocks:", file=sys.stderr)
        for v in violations:
            print(f"  {v}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
