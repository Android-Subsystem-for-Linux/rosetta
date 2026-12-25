"""Generates a virtual Android multi-process Service slot manifest and Kotlin constants srcjar."""

from __future__ import annotations

import argparse
import re
import zipfile
from pathlib import Path

_MAX_SLOTS = 1024
_PACKAGE_RE = re.compile(r"^[a-zA-Z_][a-zA-Z0-9_]*(\.[a-zA-Z_][a-zA-Z0-9_]*)*$")
_IDENT_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9_]*$")


def validate_inputs(
    package_name: str,
    object_name: str,
    component_prefix: str,
    process_prefix: str,
    count: int,
) -> None:
    if not _PACKAGE_RE.match(package_name):
        raise ValueError(f"Invalid package_name: {package_name!r}")
    if not _IDENT_RE.match(object_name):
        raise ValueError(f"Invalid object_name: {object_name!r}")
    if not _IDENT_RE.match(component_prefix):
        raise ValueError(f"Invalid component_prefix: {component_prefix!r}")
    if not _IDENT_RE.match(process_prefix):
        raise ValueError(f"Invalid process_prefix: {process_prefix!r}")
    if not (1 <= count <= _MAX_SLOTS):
        raise ValueError(f"Invalid slot count: {count} (must be in 1..{_MAX_SLOTS})")


def render_manifest(
    package_name: str,
    component_prefix: str,
    process_prefix: str,
    count: int,
) -> str:
    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        '<manifest xmlns:android="http://schemas.android.com/apk/res/android">',
        "    <application>",
    ]
    class_prefix = f"{package_name}.{component_prefix}"
    lines.extend(
        f'        <service android:name="{class_prefix}{index}" '
        f'android:process=":{process_prefix}{index}" '
        f'android:exported="false" />'
        for index in range(count)
    )
    lines.append("    </application>")
    lines.append("</manifest>")
    return "\n".join(lines) + "\n"


def render_kotlin(
    package_name: str,
    object_name: str,
    component_prefix: str,
    process_prefix: str,
    count: int,
) -> str:
    class_prefix = f"{package_name}.{component_prefix}"
    return (
        f"package {package_name}\n"
        "\n"
        f"/** Generated process slot manifest constants ({count} slots). */\n"
        f"object {object_name} {{\n"
        f"    const val COUNT: Int = {count}\n"
        f'    const val CLASS_PREFIX: String = "{class_prefix}"\n'
        f'    const val PROCESS_PREFIX: String = ":{process_prefix}"\n'
        "}\n"
    )


def write_srcjar(srcjar_path: Path, package_name: str, object_name: str, source: str) -> None:
    rel = f"{package_name.replace('.', '/')}/{object_name}.kt"
    with zipfile.ZipFile(srcjar_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
        zf.writestr(zi, source.encode("utf-8"), compress_type=zipfile.ZIP_DEFLATED)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate Android virtual Service slot manifest.")
    parser.add_argument("--package-name", required=True)
    parser.add_argument("--object-name", required=True)
    parser.add_argument("--component-prefix", required=True)
    parser.add_argument("--process-prefix", required=True)
    parser.add_argument("--count", type=int, required=True)
    parser.add_argument("--manifest-out", required=True)
    parser.add_argument("--srcjar-out", required=True)
    args = parser.parse_args(argv)

    validate_inputs(
        package_name=args.package_name,
        object_name=args.object_name,
        component_prefix=args.component_prefix,
        process_prefix=args.process_prefix,
        count=args.count,
    )
    manifest = render_manifest(
        package_name=args.package_name,
        component_prefix=args.component_prefix,
        process_prefix=args.process_prefix,
        count=args.count,
    )
    kotlin_src = render_kotlin(
        package_name=args.package_name,
        object_name=args.object_name,
        component_prefix=args.component_prefix,
        process_prefix=args.process_prefix,
        count=args.count,
    )
    Path(args.manifest_out).write_text(manifest, encoding="utf-8")
    write_srcjar(Path(args.srcjar_out), args.package_name, args.object_name, kotlin_src)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
