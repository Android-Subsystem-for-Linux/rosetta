"""Click `devtools docker` command and pure-asyncio HTTP/2 CONNECT tunnel."""

from __future__ import annotations

import asyncio
import os
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Protocol

import click

from ..adb import Device
from ..click_go import GoFlagCommand
from ..h2_connect import H2ConnectPool, H2ConnectStream, H2StreamError
from ..io_util import DevToolsError, UsageError, err_line, message_of, out_line, trim_space
from ..net_addr import listen_unix_socket, remove_unix_socket
from ..npipe_win import NamedPipeConn, NamedPipeServer
from ..platform_util import CancelToken, is_windows
from ..subprocess_util import exec_file

_TUNNEL_REMOTE = "localabstract:com.github.rosetta.app.docker"
_CONNECT_AUTHORITY = "docker"
_RELAY_CHUNK_BYTES = 65536


@dataclass(frozen=True)
class DockerCommandSpec:
    socket_address: str
    context_name: str


class AsyncLocalConn(Protocol):
    async def read(self, size: int = _RELAY_CHUNK_BYTES) -> bytes: ...
    async def write(self, data: bytes) -> None: ...
    async def shutdown_write(self) -> None: ...
    async def close(self) -> None: ...


class _StreamConn:
    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self._reader = reader
        self._writer = writer
        self._closed = False

    async def read(self, size: int = _RELAY_CHUNK_BYTES) -> bytes:
        try:
            return await self._reader.read(size)
        except OSError:
            return b""

    async def write(self, data: bytes) -> None:
        if not data:
            return
        self._writer.write(data)
        await self._writer.drain()

    async def shutdown_write(self) -> None:
        try:
            if self._writer.can_write_eof():
                self._writer.write_eof()
        except OSError:
            pass

    async def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if not self._writer.is_closing():
            self._writer.close()
        try:
            await self._writer.wait_closed()
        except OSError:
            pass


class _WinPipeAsyncConn:
    def __init__(self, conn: NamedPipeConn) -> None:
        self._conn = conn

    async def read(self, size: int = _RELAY_CHUNK_BYTES) -> bytes:
        return await asyncio.to_thread(self._conn.read, size)

    async def write(self, data: bytes) -> None:
        await asyncio.to_thread(self._conn.write, data)

    async def shutdown_write(self) -> None:
        await asyncio.to_thread(self._conn.shutdown_write)

    async def close(self) -> None:
        await asyncio.to_thread(self._conn.close)


def default_docker_socket() -> str:
    if is_windows():
        return r"\\.\pipe\rosetta-docker"
    home = os.environ.get("HOME", "")
    if home == "":
        raise DevToolsError("devtools docker: $HOME is not defined")
    return os.path.join(home, ".rosetta", "docker.sock")


@click.command(
    name="docker",
    cls=GoFlagCommand,
    help=(
        "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。"
        "Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\\\.\\pipe\\rosetta-docker。"
    ),
)
@click.option(
    "--socket",
    "socket_address",
    default=None,
    help="本机地址：Unix socket 路径或 Windows 命名管道",
)
@click.option(
    "--context",
    "context_name",
    default="rosetta",
    show_default=True,
    help="指向该地址的 docker context 名字",
)
@click.argument("extra", nargs=-1, type=click.UNPROCESSED)
def docker_cmd(
    socket_address: str | None,
    context_name: str,
    extra: tuple[str, ...],
) -> DockerCommandSpec:
    if extra:
        raise UsageError(f"devtools docker: 多余的参数 [{' '.join(extra)}]")
    resolved_socket = socket_address if socket_address is not None else default_docker_socket()
    return DockerCommandSpec(socket_address=resolved_socket, context_name=context_name)


async def _start_local_listener(
    address: str,
    on_conn: Callable[[AsyncLocalConn], None],
    cancel: CancelToken,
) -> tuple[str, Callable[[], Awaitable[None]]]:
    if is_windows():
        if not address.startswith("\\\\.\\pipe\\"):
            raise DevToolsError(
                f'Windows 上 --socket 须为命名管道 \\\\.\\pipe\\<名字>，收到 "{address}"'
            )
        pipe_srv = NamedPipeServer(address)
        endpoint = "npipe:///" + address.replace("\\", "/")

        async def _pipe_accept_loop() -> None:
            while not cancel.cancelled:
                try:
                    raw = await asyncio.to_thread(pipe_srv.accept)
                except Exception as exc:
                    if not cancel.cancelled:
                        err_line(f"devtools docker: {message_of(exc)}")
                    break
                if raw is None:
                    break
                on_conn(_WinPipeAsyncConn(raw))

        accept_task = asyncio.create_task(_pipe_accept_loop())

        async def _close_pipe() -> None:
            pipe_srv.close()
            if not accept_task.done():
                accept_task.cancel()
                try:
                    await accept_task
                except (asyncio.CancelledError, Exception):
                    pass

        return endpoint, _close_pipe

    abs_path = os.path.abspath(address)
    sock = listen_unix_socket(abs_path, backlog=128)
    try:
        server = await asyncio.start_unix_server(
            lambda r, w: on_conn(_StreamConn(r, w)),
            sock=sock,
        )
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        remove_unix_socket(abs_path)
        raise

    async def _close_unix() -> None:
        server.close()
        try:
            await asyncio.wait_for(server.wait_closed(), timeout=0.5)
        except TimeoutError:
            close_clients = getattr(server, "close_clients", None)
            if callable(close_clients):
                close_clients()
        remove_unix_socket(abs_path)

    return f"unix://{abs_path}", _close_unix


async def run_docker_spec(spec: DockerCommandSpec, serial: str, cancel: CancelToken) -> int:
    device = Device(serial)
    await device.resolve(cancel)
    await device.start_supervisor(cancel)
    forward_port = await device.forward(_TUNNEL_REMOTE, cancel)

    pool = H2ConnectPool("127.0.0.1", forward_port)
    active_tasks: set[asyncio.Task[None]] = set()
    active_conns: set[AsyncLocalConn] = set()

    def _on_conn(conn: AsyncLocalConn) -> None:
        if cancel.cancelled:
            close_task = asyncio.create_task(conn.close())
            active_tasks.add(close_task)
            close_task.add_done_callback(active_tasks.discard)
            return

        async def _worker() -> None:
            active_conns.add(conn)
            try:
                await _relay_docker_conn(conn, pool, device, cancel)
            finally:
                active_conns.discard(conn)

        task = asyncio.create_task(_worker())
        active_tasks.add(task)
        task.add_done_callback(active_tasks.discard)

    try:
        endpoint, close_listener = await _start_local_listener(
            spec.socket_address, _on_conn, cancel
        )
    except Exception as exc:
        await _safe_remove_forward(device, forward_port)
        raise DevToolsError(f"devtools docker: {message_of(exc)}") from exc

    try:
        await _configure_docker_context(spec.context_name, device.serial, endpoint, cancel)
        out_line(f"docker --context {spec.context_name} ...  或  export DOCKER_HOST={endpoint}")
        await cancel.wait()
        return 0
    finally:
        await close_listener()
        for conn in list(active_conns):
            await conn.close()
        pool.close_all()
        for task in list(active_tasks):
            task.cancel()
        if active_tasks:
            await asyncio.gather(*active_tasks, return_exceptions=True)
        await _safe_remove_forward(device, forward_port)


async def _read_error_body(stream: H2ConnectStream, limit: int, cancel: CancelToken) -> str:
    buf = bytearray()
    while len(buf) < limit and not cancel.cancelled:
        try:
            chunk = await stream.read(cancel)
        except H2StreamError:
            break
        if not chunk:
            break
        buf.extend(chunk[: limit - len(buf)])
    return buf.decode("utf-8", errors="replace")


async def _relay_docker_conn(
    local: AsyncLocalConn,
    pool: H2ConnectPool,
    device: Device,
    parent_cancel: CancelToken,
) -> None:
    conn_cancel, unlink = CancelToken.link(parent_cancel)
    try:
        try:
            opened = await pool.open_connect(_CONNECT_AUTHORITY, conn_cancel)
        except Exception as exc:
            await local.close()
            if not parent_cancel.cancelled:
                err_line(f"devtools docker: {message_of(exc)}")
                try:
                    await device.start_supervisor(parent_cancel)
                except Exception as start_exc:
                    err_line(f"devtools docker: {message_of(start_exc)}")
            return

        stream = opened.stream
        if opened.status != 200:
            body = await _read_error_body(stream, 4096, conn_cancel)
            stream.close()
            await local.close()
            if not parent_cancel.cancelled:
                err_line(f"devtools docker: 设备拒绝隧道: {opened.status}: {trim_space(body)}")
            return

        async def _remote_to_local() -> None:
            try:
                while not conn_cancel.cancelled:
                    chunk = await stream.read(conn_cancel)
                    if not chunk:
                        await local.shutdown_write()
                        return
                    await local.write(chunk)
            except Exception:
                conn_cancel.cancel("remote error")

        async def _local_to_remote() -> None:
            try:
                while not conn_cancel.cancelled:
                    chunk = await local.read(_RELAY_CHUNK_BYTES)
                    if not chunk:
                        await stream.end()
                        return
                    if not await stream.write(chunk):
                        return
            except Exception:
                conn_cancel.cancel("local error")

        unreg_abort = conn_cancel.add_callback(stream.close)
        try:
            await asyncio.gather(_remote_to_local(), _local_to_remote(), return_exceptions=True)
        finally:
            unreg_abort()
            stream.close()
            await local.close()
    finally:
        unlink()


async def _configure_docker_context(
    name: str,
    serial: str,
    endpoint: str,
    cancel: CancelToken,
) -> None:
    inspect = await exec_file(
        "docker",
        ["context", "inspect", name],
        timeout_ms=10_000,
        cancel=cancel,
        merge_stderr=True,
    )
    action = "update" if inspect.spawn_error == "" and inspect.exit_code == 0 else "create"
    result = await exec_file(
        "docker",
        [
            "context",
            action,
            name,
            "--description",
            f"Rosetta on {serial}",
            "--docker",
            f"host={endpoint}",
        ],
        timeout_ms=10_000,
        cancel=cancel,
        merge_stderr=True,
    )
    if result.spawn_error or result.timed_out or result.aborted or result.exit_code != 0:
        if result.spawn_error:
            reason = result.spawn_error
        elif result.aborted:
            reason = "context canceled"
        elif result.timed_out:
            reason = "context deadline exceeded"
        else:
            reason = f"exit status {result.exit_code}"
        detail = trim_space(result.stdout.decode("utf-8", errors="replace"))
        raise DevToolsError(f"docker context {action} {name}: {reason}: {detail}")


async def _safe_remove_forward(device: Device, port: int) -> None:
    try:
        await device.remove_forward(port)
    except Exception as exc:
        err_line(f"devtools docker: {message_of(exc)}")
