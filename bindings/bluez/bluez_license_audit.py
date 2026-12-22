"""Build-time license gate verifying every BlueZ file linked into libbluez_shared.so is LGPL-2.1+."""

import pathlib
import re
import sys

_SPDX_RE = re.compile(r"SPDX-License-Identifier:\s*([^\s*]+)")
_ALLOWED_LICENSES = frozenset({"LGPL-2.1-or-later"})
_FORBIDDEN_PATH_PARTS = ("/lib/bluetooth/", "/src/eir.h", "/src/sdpd")
_INCLUDE_RE = re.compile(r'^\s*#\s*include\s*"([^"]+)"', re.MULTILINE)


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        sys.stderr.write("usage: bluez_license_audit.py <bluez-files...>\n")
        return 2

    errors: list[str] = []
    for raw in argv[1:]:
        path = pathlib.Path(raw)
        posix = path.as_posix()
        errors.extend(
            f"{posix}: forbidden GPL path segment '{forbidden}'"
            for forbidden in _FORBIDDEN_PATH_PARTS
            if forbidden in posix
        )

        text = path.read_text(encoding="utf-8", errors="replace")
        head = "\n".join(text.splitlines()[:20])
        match = _SPDX_RE.search(head)
        if not match:
            errors.append(f"{posix}: missing SPDX-License-Identifier header")
        elif match.group(1) not in _ALLOWED_LICENSES:
            errors.append(
                f"{posix}: license '{match.group(1)}' not in allowed LGPL set {sorted(_ALLOWED_LICENSES)}"
            )

        errors.extend(
            f"{posix}: includes forbidden GPL header '{inc}'"
            for inc in _INCLUDE_RE.findall(text)
            if inc.endswith("eir.h") or inc.startswith("lib/")
        )

    if errors:
        for err in errors:
            sys.stderr.write(f"FAIL: {err}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
