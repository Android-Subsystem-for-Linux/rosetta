"""Shared ADB binary discovery, argument assembly, and AppTarget configuration."""

from __future__ import annotations

import os
from collections.abc import Sequence
from dataclasses import dataclass

from .net import parse_port
from .platform import is_windows
from .subprocess_util import trim_space

ADB_TIMEOUT_MS = 30_000


@dataclass(frozen=True)
class AppTarget:
    """Android application package coordinates injected by callers into ADB/tunnel tooling."""

    package: str
    devtools_authority: str = ""
    supervisor_component: str = ""
    main_activity_component: str = ""
    docker_tunnel_remote: str = ""

    def __post_init__(self) -> None:
        if not self.package:
            raise ValueError("AppTarget.package must be non-empty")
        if not self.devtools_authority:
            object.__setattr__(self, "devtools_authority", f"{self.package}.devtools")
        if not self.supervisor_component:
            object.__setattr__(
                self,
                "supervisor_component",
                f"{self.package}/com.github.asl.process.SupervisorService",
            )
        if not self.main_activity_component:
            object.__setattr__(
                self,
                "main_activity_component",
                f"{self.package}/{self.package}.MainShellActivity",
            )
        if not self.docker_tunnel_remote:
            object.__setattr__(
                self,
                "docker_tunnel_remote",
                f"localabstract:{self.package}.docker",
            )


class AdbError(Exception):
    """Raised when an ADB command or device protocol operation fails."""


def parse_port_line(text: str, kind: str) -> int:
    trimmed = trim_space(text)
    port = parse_port(trimmed)
    if port is None:
        raise AdbError(f'adb {kind} returned invalid port "{trimmed}"')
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
