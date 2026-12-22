"""Click command and pure-asyncio implementation for `runsc port-forward`."""

from __future__ import annotations

import asyncio
import contextlib

import click

from asl.devtools import edge_pb2
from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.docker_tunnel import ActiveConns, AsyncLocalConn, StreamLocalConn
from devtools_common.platform import CancelToken

from ..click_go import GoFlagCommand
from ..io_util import UsageError, err_bytes, err_line, message_of, out_line
from ..net_addr import close_server, format_host_port, listen_tcp_socket, parse_port
from ..session import EdgeSession, EdgeSessionOptions
from .runsc_types import ParsedCommand, PortForwardConfig


@click.command(
    name="port-forward",
    cls=GoFlagCommand,
    help="经 gRPC 会话转发宿主机回环 TCP 或 Unix socket 到容器回环端口。",
)
@click.option(
    "--stream",
    default=None,
    help="连接宿主机上已有的 Unix socket 路径，仅转发这一条连接",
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
    guest = parse_port(remote_text)
    if guest is None:
        raise UsageError(f'runsc port-forward: 无效的 guest 端口 "{remote_text}"')
    local_port = guest
    if has_local:
        parsed_local = parse_port(local_text, allow_zero=True)
        if parsed_local is None:
            raise UsageError(f'runsc port-forward: 无效的本机端口 "{local_text}"')
        local_port = parsed_local

    return ParsedCommand(
        start=edge_pb2.Start(port_forward=edge_pb2.PortForward(container_id=pos[0], port=guest)),
        port_forward=PortForwardConfig(unix_path=unix_path, local_port=local_port),
    )


async def _relay_conn(
    start: edge_pb2.Start,
    serial: str,
    local: AsyncLocalConn,
    parent_cancel: CancelToken,
) -> int:
    session = EdgeSession(
        EdgeSessionOptions(
            start=start,
            serial=serial,
            input_source=local,
            write_stdout=local.write,
            write_stderr=err_bytes,
            close_stdout=local.shutdown_write,
        )
    )
    try:
        return await session.run(parent_cancel)
    finally:
        await local.close()


async def run_port_forward(
    start: edge_pb2.Start,
    config: PortForwardConfig,
    serial: str,
    cancel: CancelToken,
) -> int:
    device = AsyncAdbDevice(serial)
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
        return await _relay_conn(start, device.serial, StreamLocalConn(reader, writer), cancel)

    pf = start.port_forward

    try:
        server_sock, bound_host, bound_port = listen_tcp_socket(
            "127.0.0.1", config.local_port, backlog=64
        )
    except Exception as exc:
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    lifetime, unlink = CancelToken.link(cancel)

    async def _relay(conn: AsyncLocalConn) -> None:
        await _relay_conn(start, device.serial, conn, lifetime)

    active = ActiveConns(lifetime, _relay)

    try:
        server = await asyncio.start_server(
            lambda r, w: active.on_conn(StreamLocalConn(r, w)),
            sock=server_sock,
        )
    except Exception as exc:
        with contextlib.suppress(OSError):
            server_sock.close()
        unlink()
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    out_line(
        f'转发 {format_host_port(bound_host, bound_port)} 到容器 "{pf.container_id}" 的 '
        f"127.0.0.1:{pf.port}"
    )

    wait_start = edge_pb2.Start(wait=edge_pb2.ContainerRef(container_id=pf.container_id))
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
        await active.shutdown()
        await close_server(server)

    return 0 if cancel.cancelled else wait_code
