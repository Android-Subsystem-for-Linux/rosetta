"""Shared asyncio HTTP/2 CONNECT Docker Engine tunnel and threaded loopback bridge."""

from __future__ import annotations

import asyncio
import contextlib
import json
import threading
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Protocol

from .adb_async import AsyncAdbDevice
from .adb_core import AppTarget
from .h2_connect import H2ConnectPool, H2ConnectStream, H2StreamError
from .platform import CancelError, CancelToken, new_poll_event_loop

RELAY_CHUNK_BYTES = 65536
DOCKER_CONNECT_AUTHORITY = "docker"
TLS_BUNDLE_AUTHORITY = "tls"
ErrorCallback = Callable[[str], None]


@dataclass(frozen=True)
class DockerTlsBundle:
    """Ephemeral self-signed mTLS cert/key pair minted by the device Docker tunnel."""

    cert_pem: str
    key_pem: str


async def fetch_tls_bundle(
    pool: H2ConnectPool,
    cancel: CancelToken | None = None,
) -> DockerTlsBundle:
    opened = await pool.open_connect(TLS_BUNDLE_AUTHORITY, cancel)
    try:
        await opened.stream.end()
        chunks: list[bytes] = []
        while chunk := await opened.stream.read(cancel):
            chunks.append(chunk)
        body = b"".join(chunks)
    finally:
        opened.stream.close()
    if opened.status != 200:
        detail = body[:4096].decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"CONNECT {TLS_BUNDLE_AUTHORITY} failed: {opened.status}: {detail}")
    data: object = json.loads(body.decode("utf-8"))
    if not isinstance(data, dict):
        raise RuntimeError("invalid Docker tunnel TLS bundle")
    cert_pem, key_pem = data.get("cert_pem"), data.get("key_pem")
    if not isinstance(cert_pem, str) or not isinstance(key_pem, str) or not cert_pem or not key_pem:
        raise RuntimeError("Docker tunnel TLS bundle missing PEM fields")
    return DockerTlsBundle(cert_pem=cert_pem, key_pem=key_pem)


async def wait_for_tls_bundle(
    pool: H2ConnectPool,
    forward: TunnelForward,
    cancel: CancelToken,
    *,
    timeout: float = 30.0,
) -> DockerTlsBundle:
    """Wait until EngineService binds the tunnel socket and returns its mTLS bundle."""
    deadline = time.monotonic() + timeout
    last_err = ""
    attempt = 0
    while not cancel.cancelled:
        attempt += 1
        port_before = forward.port
        try:
            return await fetch_tls_bundle(pool, cancel)
        except Exception as exc:
            if cancel.cancelled:
                raise RuntimeError("cancelled") from exc
            last_err = str(exc)
            if time.monotonic() >= deadline:
                break
            if attempt % 5 == 0:
                await forward.recover(port_before, cancel)
            if not await cancel.sleep(min(0.2, max(0.0, deadline - time.monotonic()))):
                raise RuntimeError("cancelled") from exc
    raise RuntimeError("cancelled" if cancel.cancelled else f"Docker tunnel not ready: {last_err}")


class AsyncLocalConn(Protocol):
    async def read(self, size: int = RELAY_CHUNK_BYTES) -> bytes: ...
    async def write(self, data: bytes) -> None: ...
    async def shutdown_write(self) -> None: ...
    async def close(self) -> None: ...


class StreamLocalConn:
    """AsyncLocalConn adapter for an asyncio StreamReader/StreamWriter pair."""

    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self._reader = reader
        self._writer = writer
        self._closed = False

    async def read(self, size: int = RELAY_CHUNK_BYTES) -> bytes:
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
        with contextlib.suppress(OSError):
            await self._writer.wait_closed()


def _report_error(on_error: ErrorCallback | None, msg: str) -> None:
    if on_error is not None:
        on_error(msg)


async def safe_remove_forward(
    device: AsyncAdbDevice,
    port: int,
    *,
    on_error: ErrorCallback | None = None,
) -> None:
    try:
        await device.remove_forward(port)
    except Exception as exc:
        _report_error(on_error, str(exc))


class TunnelForward:
    """Tracks the current adb forward port and serializes recovery after USB/adbd resets."""

    def __init__(
        self,
        device: AsyncAdbDevice,
        port: int,
        pool: H2ConnectPool,
        *,
        on_error: ErrorCallback | None = None,
    ) -> None:
        self._device = device
        self.port = port
        self._pool = pool
        self._on_error = on_error
        self.on_recovered: Callable[[], Awaitable[None]] | None = None
        self._lock = asyncio.Lock()

    async def recover(self, failed_port: int, cancel: CancelToken) -> bool:
        async with self._lock:
            if cancel.cancelled:
                return False
            if self.port != failed_port:
                return True
            try:
                await self._device.start_supervisor(cancel)
            except Exception as start_exc:
                _report_error(self._on_error, str(start_exc))
            old_port = self.port
            try:
                new_port = await self._device.forward(
                    self._device.require_target().docker_tunnel_remote, cancel
                )
            except Exception as fwd_exc:
                _report_error(self._on_error, f"failed to rebuild adb forward: {fwd_exc}")
                return False
            self.port = new_port
            self._pool.set_port(new_port)
            if old_port != new_port:
                await safe_remove_forward(self._device, old_port, on_error=self._on_error)
            if self.on_recovered is not None:
                try:
                    await self.on_recovered()
                except Exception as rec_exc:
                    _report_error(self._on_error, str(rec_exc))
            return True


class ActiveConns:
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
    return buf.decode("utf-8", errors="replace").strip()


async def _pump_bidirectional(
    local: AsyncLocalConn,
    stream: H2ConnectStream,
    conn_cancel: CancelToken,
) -> None:
    async def _remote_to_local() -> None:
        while not conn_cancel.cancelled:
            chunk = await stream.read(conn_cancel)
            if not chunk:
                await local.shutdown_write()
                return
            await local.write(chunk)

    async def _local_to_remote() -> None:
        while not conn_cancel.cancelled:
            chunk = await local.read(RELAY_CHUNK_BYTES)
            if not chunk:
                await stream.end()
                return
            if not await stream.write(chunk):
                raise H2StreamError("remote write failed")

    async def _wait_relay(r2l: asyncio.Task[None], l2r: asyncio.Task[None]) -> None:
        pending: set[asyncio.Task[None]] = {r2l, l2r}
        while pending:
            done, pending = await asyncio.wait(pending, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                if task.cancelled() or task.exception() is not None:
                    conn_cancel.cancel("relay error")
                    return

    unreg_abort = conn_cancel.add_callback(stream.close)
    r2l = asyncio.create_task(_remote_to_local())
    l2r = asyncio.create_task(_local_to_remote())
    try:
        with contextlib.suppress(CancelError):
            await CancelToken.race(_wait_relay(r2l, l2r), conn_cancel)
    finally:
        unreg_abort()
        for task in (r2l, l2r):
            if not task.done():
                task.cancel()
        stream.close()
        try:
            await local.close()
        finally:
            await asyncio.gather(r2l, l2r, return_exceptions=True)


async def relay_docker_conn(
    local: AsyncLocalConn,
    pool: H2ConnectPool,
    forward: TunnelForward,
    parent_cancel: CancelToken,
    *,
    authority: str = DOCKER_CONNECT_AUTHORITY,
    on_error: ErrorCallback | None = None,
) -> None:
    conn_cancel, unlink = CancelToken.link(parent_cancel)
    try:
        port_before = forward.port
        try:
            opened = await pool.open_connect(authority, conn_cancel)
        except Exception as exc:
            if parent_cancel.cancelled:
                await local.close()
                return
            _report_error(on_error, str(exc))
            if not await forward.recover(port_before, parent_cancel):
                await local.close()
                return
            try:
                opened = await pool.open_connect(authority, conn_cancel)
            except Exception as retry_exc:
                await local.close()
                if not parent_cancel.cancelled:
                    _report_error(on_error, f"重连失败: {retry_exc}")
                return

        stream = opened.stream
        if opened.status != 200:
            body = await _read_error_body(stream, 4096, conn_cancel)
            stream.close()
            await local.close()
            if not parent_cancel.cancelled:
                _report_error(on_error, f"设备拒绝隧道: {opened.status}: {body}")
            return

        await _pump_bidirectional(local, stream, conn_cancel)
    finally:
        unlink()


class LoopbackDockerBridge:
    """Runs an asyncio PollSelector thread relaying 127.0.0.1 TCP sockets through H2ConnectPool."""

    def __init__(self, serial: str, adb_bin: str = "adb", *, target: AppTarget) -> None:
        self._serial = serial
        self._adb_bin = adb_bin or "adb"
        self._target = target
        self._ready = threading.Event()
        self._state_lock = threading.Lock()
        self._stopped = False
        self._error: BaseException | None = None
        self._local_port = 0
        self._tls_bundle: DockerTlsBundle | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._cancel = CancelToken()
        self._thread = threading.Thread(
            target=self._run_thread,
            name="asl-docker-bridge",
            daemon=True,
        )

    @property
    def tls_bundle(self) -> DockerTlsBundle:
        if self._tls_bundle is None:
            raise RuntimeError("docker bridge TLS bundle is not initialized")
        return self._tls_bundle

    def start(self, timeout: float = 30.0) -> int:
        self._thread.start()
        ready = self._ready.wait(timeout=timeout)
        if self._error is not None:
            self.stop()
            raise RuntimeError(f"start in-process docker bridge: {self._error}") from self._error
        if not ready or self._local_port <= 0 or self._tls_bundle is None:
            self.stop()
            raise RuntimeError("timed out starting in-process docker bridge")
        return self._local_port

    def stop(self) -> None:
        with self._state_lock:
            self._stopped = True
            loop = self._loop
        if loop is not None and not loop.is_closed():
            with contextlib.suppress(RuntimeError):
                loop.call_soon_threadsafe(self._cancel.cancel, "close")
        if self._thread.is_alive():
            self._thread.join(timeout=10.0)

    def _run_thread(self) -> None:
        try:
            with asyncio.Runner(loop_factory=new_poll_event_loop) as runner:
                loop = runner.get_loop()
                with self._state_lock:
                    self._loop = loop
                    already_stopped = self._stopped
                if already_stopped:
                    self._cancel.cancel("close")
                    return
                runner.run(self._serve())
        except BaseException as exc:
            if not self._ready.is_set():
                self._error = exc
                self._ready.set()
        finally:
            with self._state_lock:
                self._loop = None

    async def _serve(self) -> None:
        device = AsyncAdbDevice(self._serial, self._adb_bin, target=self._target)
        await device.resolve(self._cancel)
        await device.start_supervisor(self._cancel)
        fwd_port = await device.forward(self._target.docker_tunnel_remote, self._cancel)
        pool = H2ConnectPool("127.0.0.1", fwd_port)
        forward = TunnelForward(device, fwd_port, pool)
        active = ActiveConns(
            self._cancel,
            lambda conn: relay_docker_conn(conn, pool, forward, self._cancel),
        )
        server: asyncio.Server | None = None
        try:
            self._tls_bundle = await wait_for_tls_bundle(pool, forward, self._cancel)
            server = await asyncio.start_server(
                lambda r, w: active.on_conn(StreamLocalConn(r, w)),
                host="127.0.0.1",
                port=0,
            )
            sockets = server.sockets
            if not sockets:
                raise RuntimeError("loopback bridge server bound no sockets")
            self._local_port = int(sockets[0].getsockname()[1])
            self._ready.set()
            await self._cancel.wait()
        finally:
            if server is not None:
                server.close()
                with contextlib.suppress(TimeoutError):
                    await asyncio.wait_for(server.wait_closed(), timeout=1.0)
            await active.shutdown(pool.close_all)
            await safe_remove_forward(device, forward.port)
