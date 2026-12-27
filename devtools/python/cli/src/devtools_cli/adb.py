"""DevTools-specific adb reverse bridge and AttachResult protobuf parser."""

from __future__ import annotations

import secrets

from asl.devtools import edge_pb2
from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.adb_core import ADB_TIMEOUT_MS, AdbError, AppTarget, build_adb_args
from devtools_common.platform import CancelToken
from devtools_common.subprocess_util import exec_file

from .io_util import DevToolsError

ROSETTA_APP_TARGET = AppTarget("com.github.asl.rosetta")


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


def _random_ephemeral_port() -> int:
    return 32768 + secrets.randbelow(61000 - 32768)


class ReverseBridge:
    """Manages one dedicated adb reverse mapping and content://attach invocation."""

    def __init__(self, device: AsyncAdbDevice) -> None:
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
            except AdbError as exc:
                last_error = str(exc)
                if "cannot rebind" not in last_error and "cannot bind listener" not in last_error:
                    raise DevToolsError(last_error) from exc
                port = _random_ephemeral_port()
        raise DevToolsError(last_error)

    async def attach(self, token: str, cancel: CancelToken | None = None) -> None:
        if self.remote_port <= 0:
            raise DevToolsError("adb reverse 尚未建立")
        uri = f"content://{self.device.require_target().devtools_authority}/attach/{self.remote_port}/{token}"
        full_args = build_adb_args(
            self.device.serial,
            ["shell", "-T", "content", "read", "--uri", uri],
        )
        result = await exec_file(
            self.device.adb_bin,
            full_args,
            timeout_ms=ADB_TIMEOUT_MS,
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
