"""Async ADB device resolution, forward/reverse tunnels, FGS bootstrap, and /attach handshake."""

from __future__ import annotations

import secrets
from collections.abc import Sequence

from rosetta.devtools import edge_pb2

from .io_util import DevToolsError, trim_space
from .net_addr import parse_port
from .platform_util import CancelToken
from .subprocess_util import exec_file

_AUTHORITY = "com.github.rosetta.app.devtools"
_SUPERVISOR_COMPONENT = "com.github.rosetta.app/com.github.rosetta.worker.SupervisorService"
_MAIN_ACTIVITY_COMPONENT = "com.github.rosetta.app/com.github.rosetta.app.MainActivity"
_ADB_TIMEOUT_MS = 30_000


def token_hex() -> str:
    return secrets.token_hex(16)


def parse_attach_result(data: bytes) -> None:
    if not data:
        raise DevToolsError("Android 接入回执为空")
    try:
        result = edge_pb2.AttachResult()
        result.ParseFromString(data)
    except Exception as exc:
        raise DevToolsError(f"解析 Android 接入回执失败: {exc}") from exc

    kind = result.WhichOneof("result")
    if kind == "accepted":
        return
    if kind == "error":
        raise DevToolsError(f"Android 接入失败: {result.error}")
    raise DevToolsError("Android 接入回执缺少结果")


def _parse_port_line(text: str, kind: str) -> int:
    trimmed = trim_space(text)
    port = parse_port(trimmed)
    if port is None:
        raise DevToolsError(f'adb {kind} 返回非法端口 "{trimmed}"')
    return port


class Device:
    """Fixed-serial ADB device handle."""

    def __init__(self, serial: str = "") -> None:
        self.serial = serial

    async def resolve(self, cancel: CancelToken | None = None) -> None:
        if self.serial:
            return
        output = await self.run(["get-serialno"], cancel)
        serial = trim_space(output.decode("utf-8", errors="replace"))
        if not serial or serial == "unknown":
            raise DevToolsError("未能解析 adb 设备序列号")
        self.serial = serial

    async def run(self, args: Sequence[str], cancel: CancelToken | None = None) -> bytes:
        full_args = (["-s", self.serial] if self.serial else []) + list(args)
        result = await exec_file(
            "adb",
            full_args,
            timeout_ms=_ADB_TIMEOUT_MS,
            cancel=cancel,
            merge_stderr=True,
        )
        if (err := result.format_error(f"adb {' '.join(args)}")) is not None:
            raise DevToolsError(err)
        return result.stdout

    async def start_supervisor(self, cancel: CancelToken | None = None) -> None:
        await self.resolve(cancel)
        await self.run(
            ["shell", "-T", "am", "start-foreground-service", "-n", _SUPERVISOR_COMPONENT],
            cancel,
        )

    async def start_main_activity(self, cancel: CancelToken | None = None) -> None:
        await self.resolve(cancel)
        await self.run(
            ["shell", "-T", "am", "start", "-W", "-n", _MAIN_ACTIVITY_COMPONENT],
            cancel,
        )

    async def forward(self, remote: str, cancel: CancelToken | None = None) -> int:
        await self.resolve(cancel)
        output = await self.run(["forward", "tcp:0", remote], cancel)
        return _parse_port_line(output.decode("utf-8", errors="replace"), "forward")

    async def remove_forward(self, port: int) -> None:
        if port <= 0:
            return
        await self.run(["forward", "--remove", f"tcp:{port}"], None)


def _random_ephemeral_port() -> int:
    return 32768 + secrets.randbelow(61000 - 32768)


class ReverseBridge:
    """Manages one dedicated adb reverse mapping and content://attach invocation."""

    def __init__(self, device: Device) -> None:
        self.device = device
        self.remote_port = 0

    async def open(self, local_port: int, cancel: CancelToken | None = None) -> None:
        await self.device.resolve(cancel)
        # Never use `adb reverse tcp:0`: host adb indexes its reverse allowlist by literal
        # remote spec ("tcp:0"), so concurrent `reverse tcp:0` sessions overwrite each other
        # and crash the host adb daemon (adb.cpp:526 handle_packet disallowed connect).
        port = local_port
        last_error = ""
        for _ in range(3):
            try:
                await self.device.run(
                    ["reverse", "--no-rebind", f"tcp:{port}", f"tcp:{local_port}"],
                    cancel,
                )
                self.remote_port = port
                return
            except DevToolsError as exc:
                last_error = str(exc)
                if "cannot rebind" not in last_error and "cannot bind listener" not in last_error:
                    raise
                port = _random_ephemeral_port()
        raise DevToolsError(last_error)

    async def attach(self, token: str, cancel: CancelToken | None = None) -> None:
        if self.remote_port <= 0:
            raise DevToolsError("adb reverse 尚未建立")
        uri = f"content://{_AUTHORITY}/attach/{self.remote_port}/{token}"
        full_args = (["-s", self.device.serial] if self.device.serial else []) + [
            "shell",
            "-T",
            "content",
            "read",
            "--uri",
            uri,
        ]
        result = await exec_file(
            "adb",
            full_args,
            timeout_ms=_ADB_TIMEOUT_MS,
            cancel=cancel,
            merge_stderr=False,
        )
        if (err := result.format_error("adb content attach", prefer_stderr=True)) is not None:
            raise DevToolsError(err)
        parse_attach_result(result.stdout)

    async def close(self) -> None:
        port = self.remote_port
        self.remote_port = 0
        if port <= 0:
            return
        await self.device.run(["reverse", "--remove", f"tcp:{port}"], None)
