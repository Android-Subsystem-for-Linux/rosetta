"""Extracts a single key from a Bazel workspace status file with a fallback default."""

from __future__ import annotations

import sys


def main() -> None:
    args = sys.argv[1:]
    trailing_newline = True
    if args and args[0] == "--no-newline":
        trailing_newline = False
        args = args[1:]
    if len(args) != 4:
        raise RuntimeError(
            "usage: extract_status_key.py [--no-newline] <status_file> <key> <default_value> <out_file>"
        )
    status_path, key, default_value, out_path = args
    values: dict[str, str] = {}
    with open(status_path, encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if " " in line:
                k, v = line.split(" ", 1)
                values[k] = v
    with open(out_path, "w", encoding="utf-8", newline="\n") as out:
        out.write(values.get(key, default_value) + ("\n" if trailing_newline else ""))


if __name__ == "__main__":
    main()
