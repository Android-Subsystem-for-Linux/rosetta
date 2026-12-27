"""Click `devtools docker` command backed by the shared devtools_common HTTP/2 tunnel."""

from __future__ import annotations

import asyncio
import contextlib
import os
import shutil
from collections.abc import Awaitable, Callable
from dataclasses import dataclass

import click
from click.core import ParameterSource

from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.docker_tunnel import (
    RELAY_CHUNK_BYTES,
    ActiveConns,
    AsyncLocalConn,
    StreamLocalConn,
    TunnelForward,
    relay_docker_conn,
    safe_remove_forward,
)
from devtools_common.h2_connect import H2ConnectPool
from devtools_common.platform import CancelToken, is_windows
from devtools_common.subprocess_util import exec_file

from ..adb import ROSETTA_APP_TARGET
from ..click_go import GoFlagCommand
from ..io_util import DevToolsError, UsageError, err_line, message_of, out_line
from ..net_addr import close_server, listen_unix_socket, remove_unix_socket
from ..npipe_win import NamedPipeConn, NamedPipeServer


@dataclass(frozen=True)
class DockerCommandSpec:
    socket_address: str
    context_name: str
    context_explicit: bool = False


class _WinPipeAsyncConn:
    def __init__(self, conn: NamedPipeConn) -> None:
        self._conn = conn

    async def read(self, size: int = RELAY_CHUNK_BYTES) -> bytes:
        return await asyncio.to_thread(self._conn.read, size)

    async def write(self, data: bytes) -> None:
        await asyncio.to_thread(self._conn.write, data)

    async def shutdown_write(self) -> None:
        await asyncio.to_thread(self._conn.shutdown_write)

    async def close(self) -> None:
        await asyncio.to_thread(self._conn.close)


def default_docker_socket() -> str:
    if is_windows():
        return r"\\.\pipe\asl-docker"
    home = os.environ.get("HOME", "")
    if home == "":
        raise DevToolsError("devtools docker: $HOME is not defined")
    return os.path.join(home, ".asl", "docker.sock")


@click.command(
    name="docker",
    cls=GoFlagCommand,
    help=(
        "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。"
        "Unix 上缺省监听 ~/.asl/docker.sock，Windows 上缺省监听 \\\\.\\pipe\\asl-docker。"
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
    default="asl",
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
        closed_ev = asyncio.Event()

        def _is_stopping() -> bool:
            return cancel.cancelled or closed_ev.is_set()

        def _close_late_conn(done: asyncio.Future[NamedPipeConn | None]) -> None:
            if not done.cancelled() and done.exception() is None:
                late = done.result()
                if late is not None:
                    late.close()

        async def _pipe_accept_loop() -> None:
            while not _is_stopping():
                accept_fut: asyncio.Future[NamedPipeConn | None] = asyncio.ensure_future(
                    asyncio.to_thread(pipe_srv.accept)
                )
                try:
                    raw = await asyncio.shield(accept_fut)
                except asyncio.CancelledError:
                    accept_fut.add_done_callback(_close_late_conn)
                    raise
                except Exception as exc:
                    if not _is_stopping():
                        err_line(f"devtools docker: {message_of(exc)}")
                    break
                if raw is None:
                    break
                if _is_stopping():
                    await asyncio.to_thread(raw.close)
                    break
                on_conn(_WinPipeAsyncConn(raw))

        accept_task = asyncio.create_task(_pipe_accept_loop())

        async def _close_pipe() -> None:
            closed_ev.set()
            pipe_srv.close()
            if not accept_task.done():
                try:
                    await asyncio.wait_for(asyncio.shield(accept_task), timeout=5.0)
                except TimeoutError:
                    accept_task.cancel()
                    with contextlib.suppress(asyncio.CancelledError, Exception):
                        await accept_task
                except Exception:
                    pass

        return endpoint, _close_pipe

    abs_path = os.path.abspath(address)
    sock = listen_unix_socket(abs_path, backlog=128)
    try:
        server = await asyncio.start_unix_server(
            lambda r, w: on_conn(StreamLocalConn(r, w)),
            sock=sock,
        )
    except Exception:
        with contextlib.suppress(OSError):
            sock.close()
        remove_unix_socket(abs_path)
        raise

    async def _close_unix() -> None:
        await close_server(server)
        remove_unix_socket(abs_path)

    return f"unix://{abs_path}", _close_unix


async def run_docker_spec(spec: DockerCommandSpec, serial: str, cancel: CancelToken) -> int:
    def _log_err(msg: str) -> None:
        err_line(f"devtools docker: {msg}")

    device = AsyncAdbDevice(serial, target=ROSETTA_APP_TARGET)
    await device.resolve(cancel)
    await device.start_supervisor(cancel)
    forward_port = await device.forward(ROSETTA_APP_TARGET.docker_tunnel_remote, cancel)

    pool = H2ConnectPool("127.0.0.1", forward_port)
    forward = TunnelForward(device, forward_port, pool, on_error=_log_err)
    active = ActiveConns(
        cancel,
        lambda conn: relay_docker_conn(conn, pool, forward, cancel, on_error=_log_err),
    )

    try:
        endpoint, close_listener = await _start_local_listener(
            spec.socket_address, active.on_conn, cancel
        )
    except Exception as exc:
        await safe_remove_forward(device, forward.port, on_error=_log_err)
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
        await safe_remove_forward(device, forward.port, on_error=_log_err)


async def _configure_docker_context(
    name: str,
    serial: str,
    endpoint: str,
    cancel: CancelToken,
    *,
    explicit: bool = False,
) -> bool:
    if not explicit and shutil.which("docker") is None:
        err_line(
            "devtools docker: 未找到宿主机 docker CLI，跳过 context 配置，仅提供 DOCKER_HOST 隧道"
        )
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
            f"ASL on {serial}",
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
