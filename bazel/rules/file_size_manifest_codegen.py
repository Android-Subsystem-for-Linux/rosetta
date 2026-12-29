"""Generates a Kotlin `.srcjar` recording exact build-time byte sizes of input files."""

from __future__ import annotations

import argparse
import re
import zipfile
from pathlib import Path

_PACKAGE_RE = re.compile(r"^[a-zA-Z_][a-zA-Z0-9_]*(\.[a-zA-Z_][a-zA-Z0-9_]*)*$")
_IDENT_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9_]*$")
_SAFE_NAME_RE = re.compile(r"^[A-Za-z0-9._-]+$")


def validate_inputs(
    package_name: str,
    object_name: str,
    entries: list[tuple[str, int]],
) -> None:
    if not _PACKAGE_RE.match(package_name):
        raise ValueError(f"Invalid package_name: {package_name!r}")
    if not _IDENT_RE.match(object_name):
        raise ValueError(f"Invalid object_name: {object_name!r}")
    if not entries:
        raise ValueError("entries must not be empty")
    seen: set[str] = set()
    for name, size in entries:
        if not _SAFE_NAME_RE.match(name) or name in (".", ".."):
            raise ValueError(f"Invalid manifest entry name: {name!r}")
        if name in seen:
            raise ValueError(f"Duplicate manifest entry name: {name!r}")
        if size < 0:
            raise ValueError(f"Negative file size for {name!r}: {size}")
        seen.add(name)


def parse_entry_spec(spec: str) -> tuple[str, Path]:
    name, sep, path_str = spec.partition("=")
    if not sep or not name or not path_str:
        raise ValueError(f"Expected NAME=PATH entry, got: {spec!r}")
    return name, Path(path_str)


def render_kotlin(
    package_name: str,
    object_name: str,
    entries: list[tuple[str, int]],
) -> str:
    sorted_entries = sorted(entries, key=lambda kv: kv[0])
    lines = [
        f"package {package_name}",
        "",
        f"/** Generated build-time file size manifest ({len(sorted_entries)} entries). */",
        f"object {object_name} {{",
        "    val SIZES: Map<String, Long> = mapOf(",
    ]
    for name, size in sorted_entries:
        lines.append(f'        "{name}" to {size}L,')
    lines.append("    )")
    lines.append("}")
    return "\n".join(lines) + "\n"


def write_srcjar(srcjar_path: Path, package_name: str, object_name: str, source: str) -> None:
    rel = f"{package_name.replace('.', '/')}/{object_name}.kt"
    with zipfile.ZipFile(srcjar_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
        zf.writestr(zi, source.encode("utf-8"), compress_type=zipfile.ZIP_DEFLATED)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package-name", required=True)
    parser.add_argument("--object-name", required=True)
    parser.add_argument("--srcjar-out", required=True)
    parser.add_argument(
        "--entry",
        action="append",
        default=[],
        help="Mapping <logical_name>=<file_path>",
    )
    args = parser.parse_args(argv)

    entries: list[tuple[str, int]] = []
    for raw in args.entry:
        name, file_path = parse_entry_spec(raw)
        entries.append((name, file_path.stat().st_size))

    validate_inputs(
        package_name=args.package_name,
        object_name=args.object_name,
        entries=entries,
    )
    source = render_kotlin(
        package_name=args.package_name,
        object_name=args.object_name,
        entries=entries,
    )
    write_srcjar(Path(args.srcjar_out), args.package_name, args.object_name, source)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
