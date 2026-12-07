"""adb device resolution, Supervisor cold-start, forward/reverse tunnels, and Attach receipt."""

from __future__ import annotations

import secrets
from collections.abc import Sequence
from typing import Literal

from rosetta.runsc import runsc_pb2

from .io_util import DevToolsError, message_of, trim_space
from .platform_util import CancelToken
from .subprocess_util import exec_file

_SUPERVISOR_SERVICE = "com.github.rosetta.app/com.github.rosetta.worker.SupervisorService"
_ATTACH_URI_PREFIX = "content://com.github.rosetta.app.devtools/attach"
_ADB_TIMEOUT_MS = 10_000
_ADB_CLEANUP_TIMEOUT_MS = 5_000

AttachOutcome = Literal["accepted", "need_supervisor"]


class Device:
    """adb wrapper bound to a single optional Android device serial."""

    def __init__(self, serial: str = "") -> None:
        self.serial = serial

    def resolve(self, cancel: CancelToken | None = None) -> None:
        output = self._run(["get-serialno"], _ADB_TIMEOUT_MS, cancel)
        serial = trim_space(output.decode("utf-8", errors="replace"))
        if serial == "" or serial == "unknown" or "\n" in serial or "\r" in serial:
            raise DevToolsError(f'adb 未选择唯一在线设备: "{serial}"')
        self.serial = serial

    def start_supervisor(self, cancel: CancelToken | None = None) -> None:
        output = self._run(
            ["shell", "am", "start-foreground-service", "-n", _SUPERVISOR_SERVICE],
            _ADB_TIMEOUT_MS,
            cancel,
        ).decode("utf-8", errors="replace")
        trimmed = trim_space(output)
        if (
            not trimmed.startswith("Starting service: Intent")
            or "Error" in output
            or "Exception" in output
        ):
            raise DevToolsError("supervisor 启动被拒绝: " + trimmed)

    def forward(self, remote: str, cancel: CancelToken | None = None) -> int:
        output = trim_space(
            self._run(["forward", "tcp:0", remote], _ADB_TIMEOUT_MS, cancel).decode(
                "utf-8", errors="replace"
            )
        )
        try:
            port = int(output, 10)
        except ValueError:
            port = -1
        if output == "" or port <= 0 or port > 65535:
            raise DevToolsError(f'adb forward 没有返回端口: "{output}"')
        return port

    def remove_forward(self, port: int) -> None:
        self._run(["forward", "--remove", f"tcp:{port}"], _ADB_CLEANUP_TIMEOUT_MS)

    def reverse(self, device_port: int, host_port: int, cancel: CancelToken | None = None) -> None:
        self._run(
            ["reverse", "--no-rebind", f"tcp:{device_port}", f"tcp:{host_port}"],
            _ADB_TIMEOUT_MS,
            cancel,
        )

    def remove_reverse(self, port: int) -> None:
        self._run(["reverse", "--remove", f"tcp:{port}"], _ADB_CLEANUP_TIMEOUT_MS)

    def _run(
        self,
        args: Sequence[str],
        timeout_ms: int,
        cancel: CancelToken | None = None,
    ) -> bytes:
        argv = ["-s", self.serial, *args] if self.serial else list(args)
        result = exec_file("adb", argv, timeout_ms=timeout_ms, cancel=cancel, merge_stderr=True)
        if result.spawn_error or result.aborted or result.timed_out or result.exit_code != 0:
            if result.spawn_error:
                reason = result.spawn_error
            elif result.aborted:
                reason = "context canceled"
            elif result.timed_out:
                reason = "context deadline exceeded"
            else:
                reason = f"exit status {result.exit_code}"
            detail = trim_space(result.stdout.decode("utf-8", errors="replace"))
            joined = " ".join(argv)
            raise DevToolsError(
                f"adb [{joined}]: {reason}: {detail}" if detail else f"adb [{joined}]: {reason}"
            )
        return result.stdout


class ReverseBridge:
    """adb reverse tunnel + synchronous DevToolsProvider /attach receipt."""

    def __init__(self, device: Device) -> None:
        self.device = device
        self._device_port = 0

    @property
    def serial(self) -> str:
        return self.device.serial

    def open(self, host_port: int, cancel: CancelToken | None = None) -> None:
        self.device.resolve(cancel)
        port = host_port
        last_error = ""
        for _ in range(3):
            try:
                self.device.reverse(port, host_port, cancel)
                self._device_port = port
                return
            except Exception as exc:
                last_error = message_of(exc)
                if "cannot rebind" not in last_error and "cannot bind listener" not in last_error:
                    if isinstance(exc, DevToolsError):
                        raise
                    raise DevToolsError(last_error) from exc
                port = random_ephemeral_port()
        raise DevToolsError(last_error)

    def attach(self, token: str, cancel: CancelToken | None = None) -> AttachOutcome:
        uri = f"{_ATTACH_URI_PREFIX}/{self._device_port}/{token}"
        argv = (
            ["-s", self.device.serial, "shell", "-T", "content", "read", "--uri", f"'{uri}'"]
            if self.device.serial
            else ["shell", "-T", "content", "read", "--uri", f"'{uri}'"]
        )
        result = exec_file("adb", argv, timeout_ms=_ADB_TIMEOUT_MS, cancel=cancel, merge_stderr=False)
        diagnostic = trim_space(result.stderr.decode("utf-8", errors="replace")).replace(
            token, "<redacted>"
        )
        if not result.stdout:
            if result.spawn_error:
                reason = result.spawn_error
            elif result.aborted:
                reason = "context canceled"
            elif result.timed_out:
                reason = "context deadline exceeded"
            else:
                reason = f"exit status {result.exit_code}"
            raise DevToolsError(f"设备接入无回执: {reason}: {diagnostic}")

        reply = runsc_pb2.AttachResult()
        try:
            reply.ParseFromString(result.stdout)
        except Exception as exc:
            raise DevToolsError(
                f"设备接入回执无法解析: {message_of(exc)}: {result.stdout.hex()}: {diagnostic}"
            ) from exc

        kind = reply.WhichOneof("result")
        if kind == "accepted":
            return "accepted"
        if kind == "need_supervisor":
            return "need_supervisor"
        if kind == "error":
            if not reply.error:
                raise DevToolsError("设备接入拒绝: 空错误文本")
            raise DevToolsError("设备接入拒绝: " + reply.error)
        raise DevToolsError("设备接入回执缺少结果")

    def close(self) -> None:
        if self._device_port == 0:
            return
        port = self._device_port
        self._device_port = 0
        self.device.remove_reverse(port)


def random_ephemeral_port() -> int:
    raw = secrets.token_bytes(2)
    val = raw[0] | (raw[1] << 8)
    return 1024 + (val % (65536 - 1024))


def token_hex() -> str:
    return secrets.token_hex(8)
