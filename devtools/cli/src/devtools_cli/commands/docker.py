"""Click `devtools docker` command and pure-asyncio HTTP/2 CONNECT tunnel."""

from __future__ import annotations

import asyncio
import os
import shutil
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Protocol

import click
from click.core import ParameterSource

from ..adb import Device
from ..click_go import GoFlagCommand
from ..h2_connect import H2ConnectPool, H2ConnectStream, H2StreamError
from ..io_util import DevToolsError, UsageError, err_line, message_of, out_line, trim_space
from ..net_addr import close_server, listen_unix_socket, remove_unix_socket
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
    context_explicit: bool = False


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
@click.pass_context
def docker_cmd(
    ctx: click.Context,
    socket_address: str | None,
    context_name: str,
    extra: tuple[str, ...],
) -> DockerCommandSpec:
    if extra:
        raise UsageError(f"devtools docker: 多余的参数 [{' '.join(extra)}]")
    resolved_socket = socket_address if socket_address is not None else default_docker_socket()
    context_explicit = ctx.get_parameter_source("context_name") == ParameterSource.COMMANDLINE
    return DockerCommandSpec(
        socket_address=resolved_socket,
        context_name=context_name,
        context_explicit=context_explicit,
    )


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
        await close_server(server)
        remove_unix_socket(abs_path)

    return f"unix://{abs_path}", _close_unix


class _TunnelForward:
    """Tracks the current adb forward port and serializes recovery after USB/adbd resets."""

    def __init__(self, device: Device, port: int, pool: H2ConnectPool) -> None:
        self._device = device
        self.port = port
        self._pool = pool
        self._lock = asyncio.Lock()

    async def recover(self, failed_port: int, cancel: CancelToken) -> bool:
        async with self._lock:
            if cancel.cancelled:
                return False
            # Another concurrent connection already rebuilt the forward while we waited.
            if self.port != failed_port:
                return True
            try:
                await self._device.start_supervisor(cancel)
            except Exception as start_exc:
                err_line(f"devtools docker: {message_of(start_exc)}")
            old_port = self.port
            try:
                new_port = await self._device.forward(_TUNNEL_REMOTE, cancel)
            except Exception as fwd_exc:
                err_line(f"devtools docker: 重建 adb forward 失败: {message_of(fwd_exc)}")
                return False
            self.port = new_port
            self._pool.set_port(new_port)
            if old_port != new_port:
                await _safe_remove_forward(self._device, old_port)
            return True


class _ActiveConns:
    """Tracks accepted local connections synchronously so shutdown never misses unstarted tasks."""

    def __init__(
        self,
        cancel: CancelToken,
        relay: Callable[[AsyncLocalConn], Awaitable[None]],
    ) -> None:
        self._cancel = cancel
        self._relay = relay
        self.conns: set[AsyncLocalConn] = set()
        self.tasks: set[asyncio.Task[None]] = set()

    def on_conn(self, conn: AsyncLocalConn) -> None:
        self.conns.add(conn)
        if self._cancel.cancelled:

            async def _close_now() -> None:
                try:
                    await conn.close()
                finally:
                    self.conns.discard(conn)

            self._track(asyncio.create_task(_close_now()), conn)
            return

        async def _worker() -> None:
            try:
                await self._relay(conn)
            finally:
                self.conns.discard(conn)
                await conn.close()

        self._track(asyncio.create_task(_worker()), conn)

    def _track(self, task: asyncio.Task[None], conn: AsyncLocalConn) -> None:
        self.tasks.add(task)

        def _done(done: asyncio.Task[None]) -> None:
            self.tasks.discard(done)
            self.conns.discard(conn)

        task.add_done_callback(_done)

    async def shutdown(self, on_conns_closed: Callable[[], None] | None = None) -> None:
        for conn in list(self.conns):
            await conn.close()
        if on_conns_closed is not None:
            on_conns_closed()
        for task in list(self.tasks):
            task.cancel()
        if self.tasks:
            await asyncio.gather(*self.tasks, return_exceptions=True)


async def run_docker_spec(spec: DockerCommandSpec, serial: str, cancel: CancelToken) -> int:
    device = Device(serial)
    await device.resolve(cancel)
    await device.start_supervisor(cancel)
    forward_port = await device.forward(_TUNNEL_REMOTE, cancel)

    pool = H2ConnectPool("127.0.0.1", forward_port)
    forward = _TunnelForward(device, forward_port, pool)
    active = _ActiveConns(
        cancel,
        lambda conn: _relay_docker_conn(conn, pool, forward, cancel),
    )

    try:
        endpoint, close_listener = await _start_local_listener(
            spec.socket_address, active.on_conn, cancel
        )
    except Exception as exc:
        await _safe_remove_forward(device, forward.port)
        raise DevToolsError(f"devtools docker: {message_of(exc)}") from exc

    try:
        context_configured = await _configure_docker_context(
            spec.context_name,
            device.serial,
            endpoint,
            cancel,
            explicit=spec.context_explicit,
        )
        if context_configured:
            out_line(f"docker --context {spec.context_name} ...  或  export DOCKER_HOST={endpoint}")
        else:
            out_line(f"export DOCKER_HOST={endpoint}")
        await cancel.wait()
        return 0
    finally:
        await close_listener()
        await active.shutdown(pool.close_all)
        await _safe_remove_forward(device, forward.port)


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
    forward: _TunnelForward,
    parent_cancel: CancelToken,
) -> None:
    conn_cancel, unlink = CancelToken.link(parent_cancel)
    try:
        port_before = forward.port
        try:
            opened = await pool.open_connect(_CONNECT_AUTHORITY, conn_cancel)
        except Exception as exc:
            if parent_cancel.cancelled:
                await local.close()
                return
            err_line(f"devtools docker: {message_of(exc)}")
            if not await forward.recover(port_before, parent_cancel):
                await local.close()
                return
            try:
                opened = await pool.open_connect(_CONNECT_AUTHORITY, conn_cancel)
            except Exception as retry_exc:
                await local.close()
                if not parent_cancel.cancelled:
                    err_line(f"devtools docker: 重连失败: {message_of(retry_exc)}")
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
            while not conn_cancel.cancelled:
                chunk = await stream.read(conn_cancel)
                if not chunk:
                    await local.shutdown_write()
                    return
                await local.write(chunk)

        async def _local_to_remote() -> None:
            while not conn_cancel.cancelled:
                chunk = await local.read(_RELAY_CHUNK_BYTES)
                if not chunk:
                    await stream.end()
                    return
                if not await stream.write(chunk):
                    raise H2StreamError("remote write failed")

        unreg_abort = conn_cancel.add_callback(stream.close)
        r2l = asyncio.create_task(_remote_to_local())
        l2r = asyncio.create_task(_local_to_remote())
        can_task = asyncio.create_task(conn_cancel.wait())
        try:
            pending: set[asyncio.Task[None]] = {r2l, l2r}
            while pending:
                wait_set: set[asyncio.Task[None]] = set(pending)
                if not can_task.done():
                    wait_set.add(can_task)
                done, _ = await asyncio.wait(wait_set, return_when=asyncio.FIRST_COMPLETED)
                if can_task in done:
                    break
                failed = False
                for task in done:
                    pending.discard(task)
                    if task.cancelled() or task.exception() is not None:
                        failed = True
                if failed:
                    conn_cancel.cancel("relay error")
                    break
        finally:
            unreg_abort()
            if not can_task.done():
                can_task.cancel()
            for task in (r2l, l2r):
                if not task.done():
                    task.cancel()
            stream.close()
            try:
                await local.close()
            finally:
                await asyncio.gather(r2l, l2r, can_task, return_exceptions=True)
    finally:
        unlink()


async def _configure_docker_context(
    name: str,
    serial: str,
    endpoint: str,
    cancel: CancelToken,
    *,
    explicit: bool = False,
) -> bool:
    if not explicit and shutil.which("docker") is None:
        err_line("devtools docker: 未找到宿主机 docker CLI，跳过 context 配置，仅提供 DOCKER_HOST 隧道")
        return False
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
    if (err := result.format_error(f"docker context {action} {name}")) is not None:
        raise DevToolsError(err)
    return True


async def _safe_remove_forward(device: Device, port: int) -> None:
    try:
        await device.remove_forward(port)
    except Exception as exc:
        err_line(f"devtools docker: {message_of(exc)}")
