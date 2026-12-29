"""Async ADB device resolution, forward tunnels, and Supervisor/MainShellActivity launch."""

from __future__ import annotations

from collections.abc import Sequence

from .adb_core import (
    ADB_TIMEOUT_MS,
    AdbError,
    AppTarget,
    build_adb_args,
    parse_port_line,
)
from .platform import CancelToken
from .subprocess_util import exec_file, trim_space


class AsyncAdbDevice:
    """Fixed-serial async ADB device handle."""

    def __init__(
        self,
        serial: str = "",
        adb_bin: str = "adb",
        *,
        target: AppTarget | None = None,
    ) -> None:
        self.serial = serial
        self.adb_bin = adb_bin or "adb"
        self.target = target

    def require_target(self) -> AppTarget:
        if self.target is None:
            raise ValueError("AsyncAdbDevice requires an explicit AppTarget for app operations")
        return self.target

    async def resolve(self, cancel: CancelToken | None = None) -> None:
        if self.serial:
            return
        output = await self.run(["get-serialno"], cancel)
        serial = trim_space(output.decode("utf-8", errors="replace"))
        if not serial or serial == "unknown":
            raise AdbError("failed to resolve adb device serial")
        self.serial = serial

    async def run(self, args: Sequence[str], cancel: CancelToken | None = None) -> bytes:
        full_args = build_adb_args(self.serial, args)
        result = await exec_file(
            self.adb_bin,
            full_args,
            timeout_ms=ADB_TIMEOUT_MS,
            cancel=cancel,
            merge_stderr=True,
        )
        if (err := result.format_error(f"adb {' '.join(args)}")) is not None:
            raise AdbError(err)
        return result.stdout

    async def start_supervisor(self, cancel: CancelToken | None = None) -> None:
        target = self.require_target()
        await self.resolve(cancel)
        await self.run(
            ["shell", "-T", "am", "start-foreground-service", "-n", target.supervisor_component],
            cancel,
        )

    async def start_main_activity(self, cancel: CancelToken | None = None) -> None:
        target = self.require_target()
        await self.resolve(cancel)
        await self.run(
            ["shell", "-T", "am", "start", "-W", "-n", target.main_activity_component],
            cancel,
        )

    async def forward(self, remote: str, cancel: CancelToken | None = None) -> int:
        await self.resolve(cancel)
        output = await self.run(["forward", "tcp:0", remote], cancel)
        return parse_port_line(output.decode("utf-8", errors="replace"), "forward")

    async def remove_forward(self, port: int) -> None:
        if port <= 0:
            return
        await self.run(["forward", "--remove", f"tcp:{port}"], None)
