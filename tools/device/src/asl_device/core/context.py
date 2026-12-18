"""DeviceContext, launcher runfiles lookup, duration/env parsing, and device metadata."""

from __future__ import annotations

import json
import os
import re
import subprocess
from collections.abc import Sequence
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Any

from devtools_common.adb_core import resolve_adb_bin
from devtools_common.adb_sync import AdbClient

from .stats import file_digest

_HEX_RE = re.compile(r"^[0-9a-fA-F]+$")
_DURATION_TOKEN_RE = re.compile(r"(\d+(?:\.\d+)?)(ns|us|µs|ms|s|m|h)")


class ExitCodeError(Exception):
    """Carries a specific process exit status to the CLI top level."""

    def __init__(self, code: int) -> None:
        super().__init__(f"exit status {code}")
        self.code = code


def check_exit_code(code: int) -> None:
    if code != 0:
        raise ExitCodeError(code)


@dataclass(frozen=True)
class LauncherContext:
    config: dict[str, str]
    data_paths: dict[str, str]
    runfiles_dir: str

    @classmethod
    def from_env(cls) -> LauncherContext:
        raw = os.environ.get("COSMO_LAUNCHER_CONTEXT", "")
        if not raw:
            return cls(config={}, data_paths={}, runfiles_dir=os.environ.get("RUNFILES_DIR", ""))
        payload = json.loads(raw)
        return cls(
            config={str(k): str(v) for k, v in payload.get("config", {}).items()},
            data_paths={str(k): str(v) for k, v in payload.get("data_paths", {}).items()},
            runfiles_dir=str(payload.get("runfiles_dir", "")),
        )


def default_bazel_config() -> str:
    return LauncherContext.from_env().config.get("default_bazel_config", "")


def parse_env_pairs(values: Sequence[str]) -> list[str]:
    out: list[str] = []
    for item in values:
        if "=" not in item or item.startswith("="):
            raise ValueError(f"{item!r} is not NAME=VALUE")
        out.append(item)
    return out


def parse_duration_seconds(raw: str) -> float:
    """Parse a Go-style duration string (e.g. '60s', '2m', '1m30s', '500ms') or float seconds."""
    text = raw.strip()
    if not text:
        return 0.0
    try:
        return float(text)
    except ValueError:
        pass
    units = {
        "ns": 1e-9,
        "us": 1e-6,
        "µs": 1e-6,
        "ms": 1e-3,
        "s": 1.0,
        "m": 60.0,
        "h": 3600.0,
    }
    pos = 0
    total = 0.0
    for match in _DURATION_TOKEN_RE.finditer(text):
        if match.start() != pos:
            raise ValueError(f"invalid duration {raw!r}")
        total += float(match.group(1)) * units[match.group(2)]
        pos = match.end()
    if pos != len(text):
        raise ValueError(f"invalid duration {raw!r}")
    return total


def format_go_duration(seconds: float) -> str:
    if seconds <= 0:
        return "0s"
    if seconds == int(seconds):
        return f"{int(seconds)}s"
    ms = int(round(seconds * 1000))
    return f"{ms}ms"


def git_head(root: str) -> str:
    res = subprocess.run(
        ["git", "-C", root, "rev-parse", "HEAD"],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=False,
    )
    if res.returncode != 0:
        return ""
    return res.stdout.decode("utf-8", errors="replace").strip()


@dataclass(frozen=True)
class DeviceMeta:
    serial: str
    model: str
    hardware: str
    soc: str
    sdk: str
    build_fp: str
    git_commit: str
    apk_sha256: str
    debuggable: bool

    def gfx_identity(self) -> dict[str, Any]:
        return {
            "device": self.serial,
            "model": self.model,
            "soc": self.soc,
            "sdk": self.sdk,
            "git_commit": self.git_commit,
            "apk_sha256": self.apk_sha256,
            "debuggable": self.debuggable,
        }


@dataclass
class DeviceContext:
    root: str
    name: str
    serial: str = ""
    report: str = ""
    mask: str = ""
    bazel_config: str = ""
    resolved_bazel: str = ""
    launcher: LauncherContext = field(default_factory=LauncherContext.from_env)

    @classmethod
    def create(
        cls,
        name: str,
        *,
        serial: str = "",
        report: str = "",
        mask: str = "",
        bazel_config: str | None = None,
        create_report_dir: bool = True,
    ) -> DeviceContext:
        root = os.environ.get("BUILD_WORKSPACE_DIRECTORY") or os.path.abspath(
            os.path.join(os.path.dirname(__file__), "..", "..", "..", "..")
        )
        if mask and not _HEX_RE.match(mask):
            raise ValueError(f"--mask {mask!r} is not hexadecimal")
        launcher = LauncherContext.from_env()
        cfg = (
            bazel_config
            if bazel_config is not None
            else launcher.config.get("default_bazel_config", "")
        )
        resolved_serial = serial if serial else os.environ.get("ANDROID_SERIAL", "")
        ctx = cls(
            root=root,
            name=name,
            serial=resolved_serial,
            mask=mask,
            bazel_config=cfg,
            launcher=launcher,
        )
        if create_report_dir:
            rel_report = (
                report
                if report
                else os.path.join(
                    "tests",
                    "build",
                    "reports",
                    f"{name}-{datetime.now().strftime('%Y%m%d-%H%M%S')}",
                )
            )
            ctx.report = ctx.path(rel_report)
            os.makedirs(ctx.report, exist_ok=True)
        elif report:
            ctx.report = ctx.path(report)
        return ctx

    def path(self, target: str) -> str:
        if not target:
            return ""
        if os.path.isabs(target):
            return target
        return os.path.join(self.root, target)

    def resolve_data(self, key: str) -> str:
        resolved = self.launcher.data_paths.get(key, "")
        if not resolved:
            raise RuntimeError(
                f"runfile key {key!r} is empty; invoke via `bazel run //tools/device -- ...`"
            )
        return resolved

    def cli(self) -> str:
        resolved = self.launcher.data_paths.get("devtools", "")
        if resolved and os.path.isfile(resolved):
            return resolved
        return os.path.join(self.root, "bazel-bin", "devtools", "cli", "devtools")

    def taskset(self, argv: Sequence[str]) -> list[str]:
        if not self.mask:
            return list(argv)
        return ["taskset", self.mask, *argv]

    def new_adb(self) -> AdbClient:
        return AdbClient(serial=self.serial, adb_bin=resolve_adb_bin(self.root))

    def record_digests(self, *paths: str) -> None:
        lines = [f"{file_digest(p)}  {p}\n" for p in paths]
        Path(self.report, "binaries.sha256").write_text("".join(lines), encoding="utf-8")

    def collect_device_meta(
        self,
        adb: AdbClient,
        pkg: str = "",
        *,
        require_apk: bool = False,
    ) -> DeviceMeta:
        apk_sha = ""
        debuggable = False
        if pkg:
            try:
                apk_sha = adb.installed_sha256(pkg)
            except Exception:
                if require_apk:
                    raise
            try:
                dump = adb.shell("dumpsys", "package", pkg)
                debuggable = "DEBUGGABLE" in dump
            except Exception:
                pass
        return DeviceMeta(
            serial=self.serial,
            model=adb.getprop("ro.product.model"),
            hardware=adb.getprop("ro.hardware"),
            soc=adb.getprop("ro.soc.model"),
            sdk=adb.getprop("ro.build.version.sdk"),
            build_fp=adb.getprop("ro.build.fingerprint"),
            git_commit=git_head(self.root),
            apk_sha256=apk_sha,
            debuggable=debuggable,
        )
