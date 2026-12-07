"""Click command and pure-asyncio implementation for `runsc port-forward`."""

from __future__ import annotations

import asyncio
import re

import click
from rosetta.runsc import runsc_pb2

from ..adb import Device
from ..click_go import GoFlagCommand
from ..io_util import UsageError, err_bytes, err_line, message_of, out_line
from ..net_addr import format_host_port, listen_tcp_socket
from ..platform_util import CancelToken
from ..session import EdgeSession, EdgeSessionOptions
from .runsc_types import ParsedCommand, PortForwardConfig

_DIGITS_RE = re.compile(r"^\d+$")


def _parse_port(text: str) -> int:
    if not _DIGITS_RE.match(text):
        return -1
    val = int(text, 10)
    return val if 0 <= val <= 65535 else -1


@click.command(
    name="port-forward",
    cls=GoFlagCommand,
    help="经 gRPC 会话转发宿主机回环 TCP 或 Unix socket 到容器回环端口。",
)
@click.option(
    "--stream",
    default=None,
    help="连接 Mac 上已有的 Unix socket 路径，仅转发这一条连接",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def port_forward_cmd(stream: str | None, pos: tuple[str, ...]) -> ParsedCommand:
    unix_path = ""
    if stream is not None:
        if stream == "":
            raise UsageError("runsc port-forward: 本机 Unix socket 路径不能为空")
        unix_path = stream
    if len(pos) != 2 or pos[0] == "":
        raise UsageError(f"runsc port-forward: 需要容器 ID 和端口，收到 [{' '.join(pos)}]")

    spec = pos[1]
    colon = spec.find(":")
    has_local = colon >= 0
    if has_local and unix_path != "":
        raise UsageError("runsc port-forward: --stream 只接受 guest 端口")
    local_text = spec[:colon] if has_local else ""
    remote_text = spec[colon + 1 :] if has_local else spec
    guest = _parse_port(remote_text)
    if guest <= 0:
        raise UsageError(f'runsc port-forward: 无效的 guest 端口 "{remote_text}"')
    local_port = guest
    if has_local:
        local_port = _parse_port(local_text)
        if local_port < 0:
            raise UsageError(f'runsc port-forward: 无效的本机端口 "{local_text}"')

    return ParsedCommand(
        start=runsc_pb2.Start(port_forward=runsc_pb2.PortForward(container_id=pos[0], port=guest)),
        port_forward=PortForwardConfig(unix_path=unix_path, local_port=local_port),
    )


class _StreamReaderInput:
    def __init__(self, reader: asyncio.StreamReader) -> None:
        self._reader = reader

    async def read(self, size: int) -> bytes:
        try:
            return await self._reader.read(size)
        except OSError:
            return b""

    def close(self) -> None:
        pass


async def _relay_stream(
    start: runsc_pb2.Start,
    serial: str,
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    parent_cancel: CancelToken,
) -> int:
    combined, unlink = CancelToken.link(parent_cancel)

    def _close_writer() -> None:
        if not writer.is_closing():
            writer.close()

    unreg = combined.add_callback(_close_writer)

    async def _write_stdout(data: bytes) -> None:
        writer.write(data)
        await writer.drain()

    def _close_stdout() -> bool:
        try:
            if writer.can_write_eof():
                writer.write_eof()
        except OSError:
            pass
        return True

    session = EdgeSession(
        EdgeSessionOptions(
            start=start,
            serial=serial,
            input_source=_StreamReaderInput(reader),
            write_stdout=_write_stdout,
            write_stderr=err_bytes,
            close_stdout=_close_stdout,
        )
    )
    try:
        return await session.run(combined)
    finally:
        combined.cancel("relay done")
        unreg()
        unlink()
        if not writer.is_closing():
            writer.close()
        try:
            await writer.wait_closed()
        except OSError:
            pass


async def run_port_forward(
    start: runsc_pb2.Start,
    config: PortForwardConfig,
    serial: str,
    cancel: CancelToken,
) -> int:
    device = Device(serial)
    try:
        await device.resolve(cancel)
    except Exception as exc:
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    if config.unix_path:
        try:
            reader, writer = await asyncio.wait_for(
                asyncio.open_unix_connection(config.unix_path), timeout=10.0
            )
        except Exception as exc:
            err_line(f"runsc port-forward: {message_of(exc)}")
            return 1
        return await _relay_stream(start, device.serial, reader, writer, cancel)

    if start.WhichOneof("command") != "port_forward":
        return 1
    pf = start.port_forward

    try:
        server_sock, bound_host, bound_port = listen_tcp_socket(
            "127.0.0.1", config.local_port, backlog=64
        )
    except Exception as exc:
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    lifetime, unlink = CancelToken.link(cancel)
    active_tasks: set[asyncio.Task[None]] = set()

    def _on_client(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        if lifetime.cancelled:
            writer.close()
            return

        async def _worker() -> None:
            await _relay_stream(start, device.serial, reader, writer, lifetime)

        task = asyncio.create_task(_worker())
        active_tasks.add(task)
        task.add_done_callback(active_tasks.discard)

    try:
        server = await asyncio.start_server(_on_client, sock=server_sock)
    except Exception as exc:
        try:
            server_sock.close()
        except OSError:
            pass
        unlink()
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    out_line(
        f'转发 {format_host_port(bound_host, bound_port)} 到容器 "{pf.container_id}" 的 '
        f"127.0.0.1:{pf.port}"
    )

    wait_start = runsc_pb2.Start(wait=runsc_pb2.ContainerRef(container_id=pf.container_id))
    wait_session = EdgeSession(
        EdgeSessionOptions(
            start=wait_start,
            serial=device.serial,
            input_source=None,
            write_stdout=lambda _: None,
            write_stderr=err_bytes,
        )
    )

    try:
        wait_code = await wait_session.run(lifetime)
    finally:
        lifetime.cancel("port-forward finished")
        unlink()
        server.close()
        for task in list(active_tasks):
            task.cancel()
        if active_tasks:
            await asyncio.gather(*active_tasks, return_exceptions=True)
        try:
            await asyncio.wait_for(server.wait_closed(), timeout=0.5)
        except TimeoutError:
            close_clients = getattr(server, "close_clients", None)
            if callable(close_clients):
                close_clients()

    return 0 if cancel.cancelled else wait_code
