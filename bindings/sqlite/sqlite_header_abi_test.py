"""Validates the SQLite header/runtime version contract for `bindings/sqlite`.

`@bench_sqlite` currently supplies `sqlite3.h` 3.55.0 (`SQLITE_VERSION_NUMBER 3055000`) while
`androidx.sqlite:sqlite-bundled:2.7.1` ships `libsqliteJni.so` compiled from SQLite 3.50.1.
This check verifies the declared versions match the pinned header and that every required
`sqlite3_*` symbol in `_SQLITE_REQUIRED_EXPORTS` is declared in `sqlite3.h`, forcing an explicit
ABI review whenever either side changes.
"""

from __future__ import annotations

import os
import pathlib
import re
import sys

EXPECTED_HEADER_VERSION = "3.55.0"
EXPECTED_HEADER_VERSION_NUMBER = "3055000"


def _resolve_header_path(raw: str) -> pathlib.Path:
    runfiles_dir = os.environ.get("RUNFILES_DIR") or os.environ.get("TEST_SRCDIR")
    if runfiles_dir:
        return pathlib.Path(runfiles_dir) / raw
    return pathlib.Path(raw)


def main() -> int:
    header_path = _resolve_header_path(sys.argv[1])
    required_symbols = [s for s in sys.argv[2:] if s.startswith("sqlite3_")]
    header = header_path.read_text(encoding="utf-8")

    ver_match = re.search(r'#define\s+SQLITE_VERSION\s+"([^"]+)"', header)
    num_match = re.search(r"#define\s+SQLITE_VERSION_NUMBER\s+(\d+)", header)
    if not ver_match or not num_match:
        print(f"missing SQLITE_VERSION macros in {header_path}", file=sys.stderr)
        return 1
    if (
        ver_match.group(1) != EXPECTED_HEADER_VERSION
        or num_match.group(1) != EXPECTED_HEADER_VERSION_NUMBER
    ):
        print(
            "sqlite3.h version changed "
            f"({ver_match.group(1)}/{num_match.group(1)} != "
            f"{EXPECTED_HEADER_VERSION}/{EXPECTED_HEADER_VERSION_NUMBER}); "
            "re-verify compatibility with libsqliteJni.so (3.50.1) and update contract",
            file=sys.stderr,
        )
        return 1

    missing = [
        sym for sym in required_symbols if not re.search(rf"\b{re.escape(sym)}\s*\(", header)
    ]
    if missing:
        print(f"sqlite3.h missing required declarations: {missing}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
