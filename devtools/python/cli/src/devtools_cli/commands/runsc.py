"""Click `runsc` command group and async execution driver."""

from __future__ import annotations

import asyncio
import contextlib
import os
import selectors
import sys
import threading
from collections.abc import Sequence

import click

from asl.devtools import edge_pb2
from devtools_common.platform import CancelToken

from .._version import REVISION
from ..click_go import GoBoolFlag, GoFlagCommand, GoFlagGroup, invoke_click
from ..io_util import DevToolsError, UsageError, err_bytes, message_of, out, out_bytes, out_line
from ..metrics import start_metric_server
from ..session import EdgeSession, EdgeSessionOptions
from ..spec import validate_network_bind
from .runsc_inspect import INSPECT_COMMANDS, make_help_group
from .runsc_lifecycle import LIFECYCLE_COMMANDS
from .runsc_port_forward import port_forward_cmd, run_port_forward
from .runsc_spec import SPEC_COMMANDS
from .runsc_types import ParseContext, ParsedCommand

_OCI_SPEC_VERSION = "1.3.0"


class _AsyncStdinInput:
    """Poll-driven daemon thread reading fd 0 lazily on first read without mutating O_NONBLOCK."""

    def __init__(self, fd: int | None = None) -> None:
        self._fd = fd
        self._loop: asyncio.AbstractEventLoop | None = None
        self._queue: asyncio.Queue[bytes] | None = None
        self._slots = threading.Semaphore(16)
        self._closed = False
        self._started = False
        self._lock = threading.Lock()
        self._wake_r = -1
        self._wake_w = -1
        self._thread: threading.Thread | None = None

    def _start(self) -> bool:
        with self._lock:
            if self._closed:
                return False
            if self._started:
                return True
            fd = sys.stdin.fileno() if self._fd is None else self._fd
            loop = asyncio.get_running_loop()
            queue: asyncio.Queue[bytes] = asyncio.Queue()
            wake_r, wake_w = os.pipe()
            try:
                os.set_blocking(wake_r, False)
                os.set_blocking(wake_w, False)
                self._fd = fd
                self._loop = loop
                self._queue = queue
                self._wake_r = wake_r
                self._wake_w = wake_w
                self._started = True
                self._thread = threading.Thread(
                    target=self._run_reader,
                    name="devtools-stdin-reader",
                    daemon=True,
                )
                self._thread.start()
            except Exception:
                self._started = False
                self._wake_r = -1
                self._wake_w = -1
                for pfd in (wake_r, wake_w):
                    with contextlib.suppress(OSError):
                        os.close(pfd)
                raise
            return True

    def _enqueue(self, data: bytes) -> None:
        loop = self._loop
        queue = self._queue
        if loop is None or queue is None:
            return
        with contextlib.suppress(RuntimeError):
            loop.call_soon_threadsafe(queue.put_nowait, data)

    def _run_reader(self) -> None:
        assert self._fd is not None
        fd = self._fd
        sel = selectors.PollSelector()
        try:
            sel.register(self._wake_r, selectors.EVENT_READ, "wake")
            try:
                sel.register(fd, selectors.EVENT_READ, "stdin")
                pollable = True
            except (OSError, ValueError):
                pollable = False

            while not self._is_closed():
                if pollable:
                    try:
                        ready = sel.select()
                    except InterruptedError:
                        continue
                    except OSError:
                        break
                    if any(key.data == "wake" for key, _ in ready):
                        break
                self._slots.acquire()
                if self._is_closed():
                    break
                try:
                    chunk = os.read(fd, 16 * 1024)
                except InterruptedError:
                    self._slots.release()
                    continue
                except OSError:
                    self._enqueue(b"")
                    return
                self._enqueue(chunk)
                if not chunk:
                    return
        finally:
            with contextlib.suppress(Exception):
                sel.close()
            self._close_wake_read()

    def _close_wake_read(self) -> None:
        with self._lock:
            r_fd = self._wake_r
            self._wake_r = -1
        if r_fd >= 0:
            with contextlib.suppress(OSError):
                os.close(r_fd)

    def _is_closed(self) -> bool:
        # Method read prevents mypy from narrowing _closed across concurrent close().
        return self._closed

    async def read(self, _size: int) -> bytes:
        if not self._start():
            return b""
        queue = self._queue
        if queue is None or (self._closed and queue.empty()):
            return b""
        chunk = await queue.get()
        if chunk:
            self._slots.release()
        return chunk

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            w_fd = self._wake_w
            self._wake_w = -1
            started = self._started
        if not started:
            return
        self._slots.release()
        if w_fd >= 0:
            with contextlib.suppress(OSError):
                os.write(w_fd, b"\x01")
            with contextlib.suppress(OSError):
                os.close(w_fd)
        self._enqueue(b"")


@click.group(
    name="runsc",
    cls=GoFlagGroup,
    invoke_without_command=True,
    help="通过 Android DevToolsProvider 管理与调试容器。",
)
@click.option(
    "--version",
    "show_version",
    cls=GoBoolFlag,
    default=False,
    help="显示本机 runsc 的源码版本和 OCI 规范版本",
)
@click.option(
    "--network",
    type=click.Choice(("sandbox", "none", "host")),
    default=None,
    help="新容器的网络：sandbox 经 NAT 网关出网，none 只有回环，host 直通宿主网络栈；缺省按 OCI annotation，没有时为 sandbox",
)
@click.option(
    "--network-bind",
    default=None,
    help="将新容器出站流量与 DNS 绑定到指定 Android 网络（wifi/cellular/ethernet/vpn/bluetooth/usb 或 iface:<接口名>）",
)
@click.pass_context
def runsc_group(
    ctx: click.Context,
    show_version: bool,
    network: str | None,
    network_bind: str | None,
) -> ParsedCommand | None:
    if not isinstance(ctx.obj, ParseContext):
        ctx.obj = ParseContext()
    ctx.obj.network = network or ""
    if network_bind is not None:
        try:
            validate_network_bind(network_bind)
        except DevToolsError as exc:
            raise UsageError(f"runsc: --network-bind: {message_of(exc)}") from exc
        if network == "none":
            raise UsageError(f"runsc: --network-bind={network_bind} 不能与 --network=none 同时使用")
        ctx.obj.network_bind = network_bind
    else:
        ctx.obj.network_bind = ""

    if show_version:

        def _print_version() -> None:
            out_line(f"runsc version asl {REVISION}")
            out_line(f"spec: {_OCI_SPEC_VERSION}")

        return ParsedCommand(local=_print_version)

    if ctx.invoked_subcommand is None:
        raise UsageError("runsc: 缺子命令；使用 runsc --help 查看用法")
    return None


@click.command(name="flags", cls=GoFlagCommand, help="列出本机 runsc 支持的全局选项。")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def flags_cmd(pos: tuple[str, ...]) -> ParsedCommand:
    if pos:
        raise UsageError(f"runsc flags: 不接受位置参数，收到 [{' '.join(pos)}]")

    def _print_flags() -> None:
        lines: list[str] = []
        for param in runsc_group.params:
            if isinstance(param, click.Option):
                opt_names = ", ".join(param.opts)
                lines.append(f"  {opt_names}\n    \t{param.help or ''}")
        out("\n".join(lines) + "\n")

    return ParsedCommand(local=_print_flags)


for _cmd in (*SPEC_COMMANDS, *LIFECYCLE_COMMANDS, *INSPECT_COMMANDS, port_forward_cmd, flags_cmd):
    runsc_group.add_command(_cmd)
runsc_group.add_command(make_help_group(runsc_group))


def parse_runsc_args(args: Sequence[str], serial: str) -> ParsedCommand:
    """Parse `runsc` argv using the Click command tree without executing remote calls."""
    result = invoke_click(runsc_group, "runsc", args, obj=ParseContext(serial=serial))
    if result is None:
        return ParsedCommand(local=lambda: None)
    assert isinstance(result, ParsedCommand)
    return result


async def execute_runsc_parsed(parsed: ParsedCommand, serial: str, cancel: CancelToken) -> int:
    if parsed.local is not None:
        parsed.local()
        return 0
    if parsed.metric_server is not None:
        return await start_metric_server(parsed.metric_server, serial, cancel)
    if parsed.port_forward is not None:
        assert parsed.start is not None
        return await run_port_forward(parsed.start, parsed.port_forward, serial, cancel)
    assert parsed.start is not None
    if parsed.stdout_path is not None:
        return await _run_session_to_file(
            parsed.start, serial, parsed.stdout_path, cancel, parsed.retained_id
        )
    code = await _run_session(parsed.start, serial, cancel)
    if code == 0 and parsed.retained_id:
        out_line(parsed.retained_id)
    return code


async def run_runsc(args: Sequence[str], serial: str, cancel: CancelToken) -> int:
    parsed = parse_runsc_args(args, serial)
    return await execute_runsc_parsed(parsed, serial, cancel)


async def _run_session(start: edge_pb2.Start, serial: str, cancel: CancelToken) -> int:
    session = EdgeSession(
        EdgeSessionOptions(
            start=start,
            serial=serial,
            input_source=_AsyncStdinInput(),
            write_stdout=out_bytes,
            write_stderr=err_bytes,
        )
    )
    return await session.run(cancel)


async def _run_session_to_file(
    start: edge_pb2.Start,
    serial: str,
    file_path: str,
    cancel: CancelToken,
    retained_id: str | None,
) -> int:
    with contextlib.ExitStack() as stack:
        try:
            fp = stack.enter_context(open(file_path, "wb"))
        except OSError as exc:
            raise DevToolsError(f"runsc: {message_of(exc)}") from exc

        def _write(data: bytes) -> None:
            fp.write(data)
            fp.flush()

        session = EdgeSession(
            EdgeSessionOptions(
                start=start,
                serial=serial,
                input_source=_AsyncStdinInput(),
                write_stdout=_write,
                write_stderr=err_bytes,
            )
        )
        code = await session.run(cancel)
        if code == 0 and retained_id:
            _write((retained_id + "\n").encode("utf-8"))
        return code
