"""Loopback TCP to HTTP/2 CONNECT bridge backed by devtools_common.h2_connect."""

from __future__ import annotations

import asyncio
import threading

from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.adb_core import DOCKER_TUNNEL_REMOTE
from devtools_common.h2_connect import H2ConnectPool, H2ConnectStream, H2StreamError
from devtools_common.platform import CancelError, CancelToken, new_poll_event_loop

_CONNECT_AUTHORITY = "docker"
_RELAY_CHUNK_BYTES = 65536


class LoopbackH2Bridge:
    """Runs an asyncio PollSelector thread relaying 127.0.0.1 sockets into H2ConnectPool."""

    def __init__(self, serial: str, adb_bin: str = "adb") -> None:
        self._serial = serial
        self._adb_bin = adb_bin or "adb"
        self._ready = threading.Event()
        self._error: BaseException | None = None
        self._local_port = 0
        self._loop: asyncio.SelectorEventLoop | None = None
        self._cancel = CancelToken()
        self._thread = threading.Thread(
            target=self._run_thread,
            name="asl-docker-bridge",
            daemon=True,
        )

    def start(self) -> int:
        self._thread.start()
        self._ready.wait(timeout=30.0)
        if self._error is not None:
            raise RuntimeError(f"start in-process docker bridge: {self._error}") from self._error
        if self._local_port <= 0:
            raise RuntimeError("timed out starting in-process docker bridge")
        return self._local_port

    def stop(self) -> None:
        loop = self._loop
        if loop is not None and not loop.is_closed():
            loop.call_soon_threadsafe(self._cancel.cancel, "close")
        self._thread.join(timeout=10.0)

    def _run_thread(self) -> None:
        loop = new_poll_event_loop()
        self._loop = loop
        asyncio.set_event_loop(loop)
        try:
            loop.run_until_complete(self._serve())
        except BaseException as exc:
            if not self._ready.is_set():
                self._error = exc
                self._ready.set()
        finally:
            pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
            for task in pending:
                task.cancel()
            if pending:
                loop.run_until_complete(asyncio.gather(*pending, return_exceptions=True))
            loop.close()

    async def _recover_forward(
        self,
        device: AsyncAdbDevice,
        pool: H2ConnectPool,
        lock: asyncio.Lock,
        port_box: list[int],
        failed_port: int,
    ) -> bool:
        async with lock:
            if self._cancel.cancelled:
                return False
            if port_box[0] != failed_port:
                return True
            try:
                await device.start_boss(self._cancel)
            except Exception:
                pass
            old_port = port_box[0]
            try:
                new_port = await device.forward(DOCKER_TUNNEL_REMOTE, self._cancel)
            except Exception:
                return False
            port_box[0] = new_port
            pool.set_port(new_port)
            if old_port != new_port:
                try:
                    await device.remove_forward(old_port)
                except Exception:
                    pass
            return True

    async def _relay_client(
        self,
        device: AsyncAdbDevice,
        pool: H2ConnectPool,
        recover_lock: asyncio.Lock,
        port_box: list[int],
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
    ) -> None:
        conn_cancel, unlink = CancelToken.link(self._cancel)
        try:
            port_before = port_box[0]
            try:
                opened = await pool.open_connect(_CONNECT_AUTHORITY, conn_cancel)
            except Exception:
                ok = not self._cancel.cancelled and await self._recover_forward(
                    device, pool, recover_lock, port_box, port_before
                )
                if not ok:
                    return
                try:
                    opened = await pool.open_connect(_CONNECT_AUTHORITY, conn_cancel)
                except Exception:
                    return
            stream = opened.stream
            if opened.status != 200:
                stream.close()
                return
            await self._pump_bidirectional(stream, reader, writer, conn_cancel)
        finally:
            unlink()
            if not writer.is_closing():
                writer.close()
            try:
                await writer.wait_closed()
            except OSError:
                pass

    async def _pump_bidirectional(
        self,
        stream: H2ConnectStream,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        conn_cancel: CancelToken,
    ) -> None:
        async def _r2l() -> None:
            while not conn_cancel.cancelled:
                chunk = await stream.read(conn_cancel)
                if not chunk:
                    if writer.can_write_eof():
                        writer.write_eof()
                    return
                writer.write(chunk)
                await writer.drain()

        async def _l2r() -> None:
            while not conn_cancel.cancelled:
                chunk = await reader.read(_RELAY_CHUNK_BYTES)
                if not chunk:
                    await stream.end()
                    return
                if not await stream.write(chunk):
                    raise H2StreamError("remote write failed")

        r2l = asyncio.create_task(_r2l())
        l2r = asyncio.create_task(_l2r())
        unreg = conn_cancel.add_callback(stream.close)
        try:
            pending: set[asyncio.Task[None]] = {r2l, l2r}
            while pending:
                done, pending = await asyncio.wait(pending, return_when=asyncio.FIRST_COMPLETED)
                for task in done:
                    if task.cancelled() or task.exception() is not None:
                        conn_cancel.cancel("relay error")
                        pending.clear()
                        break
        except CancelError:
            pass
        finally:
            unreg()
            for task in (r2l, l2r):
                if not task.done():
                    task.cancel()
            stream.close()
            await asyncio.gather(r2l, l2r, return_exceptions=True)

    async def _serve(self) -> None:
        device = AsyncAdbDevice(self._serial, self._adb_bin)
        await device.resolve(self._cancel)
        await device.start_boss(self._cancel)
        fwd_port = await device.forward(DOCKER_TUNNEL_REMOTE, self._cancel)
        port_box = [fwd_port]
        pool = H2ConnectPool("127.0.0.1", fwd_port)
        recover_lock = asyncio.Lock()
        active_tasks: set[asyncio.Task[None]] = set()

        def _on_client(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
            task = asyncio.create_task(
                self._relay_client(device, pool, recover_lock, port_box, reader, writer)
            )
            active_tasks.add(task)
            task.add_done_callback(active_tasks.discard)

        server = await asyncio.start_server(_on_client, host="127.0.0.1", port=0)
        try:
            sockets = server.sockets
            if not sockets:
                raise RuntimeError("loopback bridge server bound no sockets")
            self._local_port = int(sockets[0].getsockname()[1])
            self._ready.set()
            await self._cancel.wait()
        finally:
            server.close()
            try:
                await asyncio.wait_for(server.wait_closed(), timeout=1.0)
            except TimeoutError:
                pass
            pool.close_all()
            for task in list(active_tasks):
                task.cancel()
            if active_tasks:
                await asyncio.gather(*active_tasks, return_exceptions=True)
            try:
                await device.remove_forward(port_box[0])
            except Exception:
                pass
