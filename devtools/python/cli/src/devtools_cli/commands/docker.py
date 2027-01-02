"""Click `devtools docker` command backed by the shared loopback TCP -> HTTP/2 mTLS tunnel."""

from __future__ import annotations

import asyncio
import contextlib
import os
import shutil
import tempfile
from collections.abc import Awaitable, Callable
from dataclasses import dataclass

import click
from click.core import ParameterSource

from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.docker_tunnel import (
    ActiveConns,
    AsyncLocalConn,
    DockerTlsBundle,
    StreamLocalConn,
    TunnelForward,
    fetch_tls_bundle,
    relay_docker_conn,
    safe_remove_forward,
    wait_for_tls_bundle,
)
from devtools_common.h2_connect import H2ConnectPool
from devtools_common.platform import CancelToken, is_windows
from devtools_common.subprocess_util import exec_file

from ..adb import ROSETTA_APP_TARGET
from ..click_go import GoFlagCommand
from ..io_util import DevToolsError, UsageError, err_line, message_of, out_line
from ..net_addr import (
    close_server,
    format_host_port,
    is_loopback_ip,
    listen_tcp_socket,
    parse_port,
    split_host_port,
)

DEFAULT_LISTEN_ADDRESS = "127.0.0.1:0"


@dataclass(frozen=True)
class DockerCommandSpec:
    listen_host: str
    listen_port: int
    context_name: str
    context_explicit: bool = False


def parse_listen_address(address: str) -> tuple[str, int]:
    """Validate --listen loopback IP + port; rejects hostnames and non-loopback addresses."""
    split = split_host_port(address)
    if split is None or not is_loopback_ip(split[0]):
        raise UsageError(f'devtools docker: --listen 须为本机回环 IP 和端口，收到 "{address}"')
    port = parse_port(split[1], allow_zero=True)
    if port is None:
        raise UsageError(f'devtools docker: 无效的监听端口 "{split[1]}"')
    return split[0], port


def to_host_path(path: str) -> str:
    """Convert Cosmopolitan /C/... paths to native C:/... for external Windows binaries."""
    if is_windows() and len(path) >= 3 and path[0] == "/" and path[1].isalpha() and path[2] == "/":
        return f"{path[1].upper()}:/{path[3:]}"
    return path


def _mk_cert_dir() -> str:
    base: str | None = None
    if is_windows():
        for key in ("TMPDIR", "TEMP", "TMP"):
            raw = os.environ.get(key, "").strip().replace("\\", "/")
            if len(raw) >= 2 and raw[0].isalpha() and raw[1] == ":":
                raw = f"/{raw[0].upper()}/{raw[2:].lstrip('/')}"
            if raw and os.path.isdir(raw):
                base = raw
                break
    cert_dir = tempfile.mkdtemp(prefix="asl-docker-tls-", dir=base)
    with contextlib.suppress(OSError):
        os.chmod(cert_dir, 0o700)
    return cert_dir


def _write_bundle(cert_dir: str, bundle: DockerTlsBundle) -> tuple[str, str, str]:
    for name, content in (
        ("ca.pem", bundle.cert_pem),
        ("cert.pem", bundle.cert_pem),
        ("key.pem", bundle.key_pem),
    ):
        dst = os.path.join(cert_dir, name)
        tmp = f"{dst}.tmp.{os.getpid()}"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
        os.replace(tmp, dst)
    return (
        to_host_path(cert_dir),
        to_host_path(os.path.join(cert_dir, "cert.pem")),
        to_host_path(os.path.join(cert_dir, "key.pem")),
    )


@click.command(
    name="docker",
    cls=GoFlagCommand,
    help="在本机回环 TCP 上提供设备 Docker Engine 的端到端 mTLS API 隧道，并维护同名 docker context。",
)
@click.option(
    "--listen",
    "listen_address",
    default=DEFAULT_LISTEN_ADDRESS,
    show_default=True,
    help="本机回环监听地址（IP:端口，端口 0 表示自动分配）",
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
    listen_address: str,
    context_name: str,
    extra: tuple[str, ...],
) -> DockerCommandSpec:
    if extra:
        raise UsageError(f"devtools docker: 多余的参数 [{' '.join(extra)}]")
    host, port = parse_listen_address(listen_address)
    return DockerCommandSpec(
        listen_host=host,
        listen_port=port,
        context_name=context_name,
        context_explicit=ctx.get_parameter_source("context_name") == ParameterSource.COMMANDLINE,
    )


async def _start_local_listener(
    host: str,
    port: int,
    on_conn: Callable[[AsyncLocalConn], None],
) -> tuple[str, Callable[[], Awaitable[None]]]:
    sock, bound_host, bound_port = listen_tcp_socket(host, port, backlog=128)
    try:
        server = await asyncio.start_server(lambda r, w: on_conn(StreamLocalConn(r, w)), sock=sock)
    except Exception:
        with contextlib.suppress(OSError):
            sock.close()
        raise
    return f"tcp://{format_host_port(bound_host, bound_port)}", lambda: close_server(server)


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
        cancel, lambda conn: relay_docker_conn(conn, pool, forward, cancel, on_error=_log_err)
    )
    cert_dir: str | None = None
    close_listener: Callable[[], Awaitable[None]] | None = None
    try:
        current = await wait_for_tls_bundle(pool, forward, cancel)
        cert_dir = _mk_cert_dir()
        host_dir, host_cert, host_key = _write_bundle(cert_dir, current)
        endpoint, close_listener = await _start_local_listener(
            spec.listen_host, spec.listen_port, active.on_conn
        )

        async def _refresh_tls() -> None:
            nonlocal current
            assert cert_dir is not None
            fresh = await fetch_tls_bundle(pool, cancel)
            if fresh != current:
                current = fresh
                _, new_cert, new_key = _write_bundle(cert_dir, fresh)
                await _configure_docker_context(
                    spec.context_name,
                    device.serial,
                    endpoint,
                    new_cert,
                    new_key,
                    cancel,
                    explicit=spec.context_explicit,
                )

        forward.on_recovered = _refresh_tls
        configured = await _configure_docker_context(
            spec.context_name,
            device.serial,
            endpoint,
            host_cert,
            host_key,
            cancel,
            explicit=spec.context_explicit,
        )
        env_hint = f"DOCKER_HOST={endpoint} DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH={host_dir}"
        out_line(
            f"docker --context {spec.context_name} ...  或  {env_hint}" if configured else env_hint
        )
        await cancel.wait()
        return 0
    except Exception as exc:
        if cancel.cancelled:
            return 0
        if isinstance(exc, DevToolsError):
            raise
        raise DevToolsError(f"devtools docker: {message_of(exc)}") from exc
    finally:
        if close_listener is not None:
            await close_listener()
        await active.shutdown(pool.close_all)
        await safe_remove_forward(device, forward.port, on_error=_log_err)
        if cert_dir is not None:
            shutil.rmtree(cert_dir, ignore_errors=True)


async def _configure_docker_context(
    name: str,
    serial: str,
    endpoint: str,
    cert_path: str,
    key_path: str,
    cancel: CancelToken,
    *,
    explicit: bool = False,
) -> bool:
    if not explicit and shutil.which("docker") is None:
        err_line(
            "devtools docker: 未找到宿主机 docker CLI，跳过 context 配置，仅提供 DOCKER_HOST 隧道"
        )
        return False
    docker_arg = f"host={endpoint},ca={cert_path},cert={cert_path},key={key_path}"
    inspect = await exec_file(
        "docker", ["context", "inspect", name], timeout_ms=10_000, cancel=cancel, merge_stderr=True
    )
    action = "update" if inspect.spawn_error == "" and inspect.exit_code == 0 else "create"
    result = await exec_file(
        "docker",
        ["context", action, name, "--description", f"ASL on {serial}", "--docker", docker_arg],
        timeout_ms=10_000,
        cancel=cancel,
        merge_stderr=True,
    )
    if (err := result.format_error(f"docker context {action} {name}")) is not None:
        raise DevToolsError(err)
    return True
