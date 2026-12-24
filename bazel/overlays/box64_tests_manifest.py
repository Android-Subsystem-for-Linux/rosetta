#!/usr/bin/env python3
"""Parse Box64 upstream tests/CMakeLists.txt into a deterministic 64-bit or 32-bit Linux manifest JSON."""

from __future__ import annotations

import json
import pathlib
import re
import sys

_CALL_RE = re.compile(r"box64_add_test\s*\(([^)]*)\)", re.MULTILINE)
_TOKEN_RE = re.compile(r'"([^"]*)"|(\S+)')
_OPTIONS = frozenset({"32BIT", "DISABLED_ON_ANDROID"})
_ONE_VALUE_ARGS = frozenset({"REF_NUM", "ARGS2", "ANDROID_REF_NUM"})
_MULTI_VALUE_ARGS = frozenset({"ENV"})


def _strip_comments(text: str) -> list[str]:
    lines: list[str] = []
    for raw in text.splitlines():
        in_quotes = False
        cut = len(raw)
        for idx, ch in enumerate(raw):
            if ch == '"':
                in_quotes = not in_quotes
            elif ch == "#" and not in_quotes:
                cut = idx
                break
        lines.append(raw[:cut])
    return lines


def _tokenize(body: str) -> list[str]:
    return [
        match.group(1) if match.group(1) is not None else match.group(2)
        for match in _TOKEN_RE.finditer(body)
    ]


def parse_cmake_tests(cmake_text: str, *, mode: str = "64bit") -> list[dict[str, object]]:
    """Evaluate 64-bit or BOX32 32-bit box64_add_test() declarations from tests/CMakeLists.txt."""
    if mode not in ("64bit", "32bit"):
        raise ValueError(f"Unsupported mode: {mode!r}")
    want_32bit = mode == "32bit"
    active_lines: list[str] = []
    box32_depth = 0
    in_function = False

    for line in _strip_comments(cmake_text):
        stripped = line.strip()
        if not stripped:
            continue
        lower = stripped.lower()
        if lower.startswith("function("):
            in_function = True
            continue
        if lower.startswith("endfunction("):
            in_function = False
            continue
        if in_function:
            continue
        if re.match(r"^if\s*\(\s*box32\s*\)", lower):
            box32_depth += 1
            continue
        if box32_depth > 0:
            if re.match(r"^if\s*\(", lower):
                box32_depth += 1
                continue
            if re.match(r"^endif\s*\(", lower):
                box32_depth -= 1
                continue
            if want_32bit:
                active_lines.append(stripped)
            continue
        if not want_32bit:
            active_lines.append(stripped)

    tests: list[dict[str, object]] = []
    for match in _CALL_RE.finditer("\n".join(active_lines)):
        tokens = _tokenize(match.group(1))
        if len(tokens) < 2:
            raise ValueError(f"Malformed box64_add_test call: {match.group(0)!r}")
        test_name = tokens[0]
        test_num = tokens[1]
        idx = 2
        is_32bit = False
        ref_num = test_num
        args2 = ""
        env_entries: list[str] = []

        while idx < len(tokens):
            tok = tokens[idx]
            if tok in _OPTIONS:
                if tok == "32BIT":
                    is_32bit = True
                idx += 1
            elif tok in _ONE_VALUE_ARGS:
                if idx + 1 >= len(tokens):
                    raise ValueError(f"{test_name}: missing value for {tok}")
                val = tokens[idx + 1]
                if tok == "REF_NUM":
                    ref_num = val
                elif tok == "ARGS2":
                    args2 = val
                idx += 2
            elif tok in _MULTI_VALUE_ARGS:
                idx += 1
                while idx < len(tokens) and tokens[idx] not in (
                    _OPTIONS | _ONE_VALUE_ARGS | _MULTI_VALUE_ARGS
                ):
                    for raw_part in tokens[idx].split(";"):
                        part = raw_part.strip()
                        if part:
                            env_entries.append(part.replace("${CMAKE_SOURCE_DIR}", "/box64"))
                    idx += 1
            else:
                raise ValueError(f"{test_name}: unexpected argument {tok!r}")

        if is_32bit != want_32bit:
            continue

        subdir = "tests32" if want_32bit else "tests"
        tests.append(
            {
                "name": test_name,
                "program": f"{subdir}/test{test_num}",
                "args": [args2] if args2 else [],
                "reference": f"{subdir}/ref{ref_num}.txt",
                "env": env_entries,
            }
        )

    return tests


def main() -> int:
    argv = sys.argv[1:]
    mode = "64bit"
    if len(argv) >= 2 and argv[0] == "--mode":
        mode = argv[1]
        argv = argv[2:]
    if len(argv) < 2:
        print(
            "usage: box64_tests_manifest.py [--mode 64bit|32bit] <tests/CMakeLists.txt> <out.json> [data_files...]",
            file=sys.stderr,
        )
        return 2

    cmake_path = pathlib.Path(argv[0])
    out_path = pathlib.Path(argv[1])
    data_files = {pathlib.Path(p).as_posix() for p in argv[2:]}

    tests = parse_cmake_tests(cmake_path.read_text(encoding="utf-8"), mode=mode)
    if not tests:
        print(f"ERROR: no {mode} tests parsed from {cmake_path}", file=sys.stderr)
        return 1

    if data_files:
        for entry in tests:
            prog = str(entry["program"])
            ref = str(entry["reference"])
            if not any(p.endswith("/" + prog) or p == prog for p in data_files):
                print(f"ERROR: test {entry['name']} missing program {prog}", file=sys.stderr)
                return 1
            if not any(p.endswith("/" + ref) or p == ref for p in data_files):
                print(f"ERROR: test {entry['name']} missing reference {ref}", file=sys.stderr)
                return 1

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps({"tests": tests}, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
