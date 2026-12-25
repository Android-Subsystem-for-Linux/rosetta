"""Shared ADB binary discovery, argument assembly, port parsing, and Android component constants."""

from __future__ import annotations

import os
from collections.abc import Sequence

from .platform import is_windows
from .subprocess_util import trim_space

APP_PACKAGE = "com.github.asl.rosetta"
DEVTOOLS_AUTHORITY = f"{APP_PACKAGE}.devtools"
SUPERVISOR_COMPONENT = f"{APP_PACKAGE}/com.github.asl.process.SupervisorService"
MAIN_ACTIVITY_COMPONENT = f"{APP_PACKAGE}/{APP_PACKAGE}.MainActivity"
DOCKER_TUNNEL_REMOTE = f"localabstract:{APP_PACKAGE}.docker"
ADB_TIMEOUT_MS = 30_000


class AdbError(Exception):
    """Raised when an ADB command or device protocol operation fails."""


def parse_port(text: str, *, allow_zero: bool = False) -> int | None:
    """Parse an ASCII base-10 TCP port in [1, 65535] (or [0, 65535] when allow_zero=True)."""
    if not text.isascii() or not text.isdigit():
        return None
    port = int(text, 10)
    min_port = 0 if allow_zero else 1
    return port if min_port <= port <= 65535 else None


def parse_port_line(text: str, kind: str) -> int:
    trimmed = trim_space(text)
    port = parse_port(trimmed)
    if port is None:
        raise AdbError(f'adb {kind} 返回非法端口 "{trimmed}"')
    return port


def resolve_adb_bin(root: str = "") -> str:
    """Locate adb under ANDROID_HOME, ANDROID_SDK_ROOT, or <root>/local.properties, falling back to PATH."""
    exe = "adb.exe" if is_windows() else "adb"

    def _check_sdk(sdk: str) -> str:
        if not sdk:
            return ""
        candidate = os.path.join(sdk, "platform-tools", exe)
        return candidate if os.path.isfile(candidate) else ""

    for env_key in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        found = _check_sdk(os.environ.get(env_key, "").strip())
        if found:
            return found

    if root:
        props_path = os.path.join(root, "local.properties")
        if os.path.isfile(props_path):
            try:
                with open(props_path, encoding="utf-8") as fh:
                    for raw_line in fh:
                        line = raw_line.strip()
                        if not line or line[0] in ("#", "!"):
                            continue
                        if "=" in line:
                            key, val = line.split("=", 1)
                            if key.strip() == "sdk.dir":
                                unescaped = val.strip().replace(r"\:", ":").replace(r"\\", "\\")
                                found = _check_sdk(unescaped)
                                if found:
                                    return found
            except OSError:
                pass
    return "adb"


def build_adb_args(serial: str, args: Sequence[str]) -> list[str]:
    if serial:
        return ["-s", serial, *args]
    return list(args)
