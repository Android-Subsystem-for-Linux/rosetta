"""Temporary /data/local/tmp Android device workspace context manager."""

from __future__ import annotations

import os
from pathlib import Path
from types import TracebackType

from devtools_common.adb_core import APP_PACKAGE
from devtools_common.adb_sync import AdbClient

from .bazel import bazel_build
from .context import DeviceContext


class DeviceWorkspace:
    """Manages one temporary working directory on an Android device."""

    def __init__(self, adb: AdbClient, directory: str, *, owned: bool = True) -> None:
        self.adb = adb
        self.dir = directory
        self._owned = owned

    @classmethod
    def open(cls, ctx: DeviceContext) -> DeviceWorkspace:
        adb = ctx.new_adb()
        directory = adb.shell("mktemp", "-d", f"/data/local/tmp/rosetta-{ctx.name}.XXXXXX")
        if not directory.startswith("/data/local/tmp/rosetta-"):
            raise RuntimeError(f"mktemp on the device returned {directory!r}")
        ws = cls(adb, directory, owned=True)
        try:
            # The app copies inputs from here with run-as; mktemp creates 0700.
            adb.shell("chmod", "755", directory)
        except Exception:
            ws.close()
            raise
        if ctx.report:
            try:
                props = adb.shell("getprop")
                Path(ctx.report, "device-properties.txt").write_text(props + "\n", encoding="utf-8")
            except Exception:
                pass
        return ws

    @classmethod
    def reuse(cls, ctx: DeviceContext, remote_dir: str) -> DeviceWorkspace:
        adb = ctx.new_adb()
        adb.output("shell", "mkdir", "-p", remote_dir)
        return cls(adb, remote_dir, owned=False)

    def __enter__(self) -> DeviceWorkspace:
        return self

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        _exc: BaseException | None,
        _tb: TracebackType | None,
    ) -> None:
        self.close()

    def close(self) -> None:
        if self._owned and self.dir:
            try:
                self.adb.shell("rm", "-rf", self.dir)
            except Exception:
                pass

    def path(self, name: str) -> str:
        return f"{self.dir}/{name}"

    def push(self, local: str | Path, name: str) -> None:
        remote = self.path(name)
        self.adb.output("push", str(local), remote)
        self.adb.shell("chmod", "755", remote)

    def pull(self, name: str, local: str | Path) -> None:
        self.adb.output("pull", self.path(name), str(local))

    def run_as(self, *argv: str, timeout: float | None = None) -> str:
        return self.adb.run_as(APP_PACKAGE, *argv, timeout=timeout)

    def start_main_activity(self) -> None:
        self.adb.start_activity(APP_PACKAGE, f"{APP_PACKAGE}.MainActivity")

    def push_android_libs(self, ctx: DeviceContext, config: str, *targets: str) -> None:
        paths = bazel_build(ctx, config, *targets)
        for p in paths:
            self.push(p, os.path.basename(p))
