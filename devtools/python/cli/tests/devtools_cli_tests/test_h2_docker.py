"""Regression tests for HTTP/2 CONNECT flow control/cancel, Docker relay, and Win32 pipe lifecycle."""

from __future__ import annotations

import asyncio
import contextlib
import json
import unittest
from collections.abc import Coroutine
from unittest import mock

from google.protobuf import empty_pb2
from grpclib.client import Channel
from h2.config import H2Configuration
from h2.connection import H2Connection
from h2.errors import ErrorCodes
from h2.events import DataReceived, RequestReceived, StreamEnded, StreamReset, WindowUpdated

from asl.devtools import edge_grpc, edge_pb2
from devtools_cli.adb import ROSETTA_APP_TARGET
from devtools_cli.net_addr import listen_tcp_socket
from devtools_cli.session import EdgeSession, EdgeSessionOptions
from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.docker_tunnel import (
    TLS_BUNDLE_AUTHORITY,
    ActiveConns,
    StreamLocalConn,
    TunnelForward,
    relay_docker_conn,
)
from devtools_common.h2_connect import (
    H2ConnectPool,
    H2ConnectStream,
    H2StreamError,
    HeaderList,
    header_value,
)
from devtools_common.platform import CancelToken, run_poll


class _ProgrammableH2Server:
    """Test H2 CONNECT server supporting padded frames, stream resets, and reset/window tracking."""

    def __init__(self) -> None:
        self.seen_headers: list[HeaderList] = []
        self.seen_resets: list[tuple[int, int]] = []
        self.release_delayed = asyncio.Event()
        self.padded_frames_sent = 0
        self._server: asyncio.Server | None = None

    async def start(self) -> int:
        sock, _, port = listen_tcp_socket("127.0.0.1", 0)
        self._server = await asyncio.start_server(self._handle, sock=sock)
        return port

    async def stop(self) -> None:
        if self._server is not None:
            self._server.close()
            close_clients = getattr(self._server, "close_clients", None)
            if callable(close_clients):
                close_clients()
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(self._server.wait_closed(), timeout=0.5)

    async def _flush(self, conn: H2Connection, writer: asyncio.StreamWriter) -> None:
        out = conn.data_to_send()
        if out and not writer.is_closing():
            writer.write(out)
            await writer.drain()

    async def _handle(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
    ) -> None:
        conn = H2Connection(config=H2Configuration(client_side=False, header_encoding="utf-8"))
        conn.initiate_connection()
        await self._flush(conn, writer)
        stream_auth: dict[int, str] = {}
        stream_bufs: dict[int, bytearray] = {}
        window_event = asyncio.Event()
        tasks: set[asyncio.Task[None]] = set()

        async def _send_padded(stream_id: int) -> None:
            # Send > 1 MiB of padded frames + an empty padded frame to prove padding bytes are acked.
            chunk = b"P" * 15000
            pad_len = 200
            needed = len(chunk) + pad_len + 1
            for _ in range(75):
                while conn.local_flow_control_window(stream_id) < needed:
                    window_event.clear()
                    await window_event.wait()
                conn.send_data(stream_id, chunk, end_stream=False, pad_length=pad_len)
                self.padded_frames_sent += 1
                await self._flush(conn, writer)
            while conn.local_flow_control_window(stream_id) < 201:
                window_event.clear()
                await window_event.wait()
            conn.send_data(stream_id, b"", end_stream=True, pad_length=200)
            await self._flush(conn, writer)

        async def _send_delayed_chunks(stream_id: int) -> None:
            await self.release_delayed.wait()
            conn.send_data(stream_id, b"chunk-1", end_stream=False)
            await self._flush(conn, writer)
            await asyncio.sleep(0)
            conn.send_data(stream_id, b"chunk-2", end_stream=True)
            await self._flush(conn, writer)

        def _spawn(coro: Coroutine[object, object, None]) -> None:
            t = asyncio.create_task(coro)
            tasks.add(t)
            t.add_done_callback(tasks.discard)

        try:
            while True:
                data = await reader.read(65536)
                if not data:
                    return
                for ev in conn.receive_data(data):
                    if isinstance(ev, RequestReceived):
                        hdrs: HeaderList = [(str(k), str(v)) for k, v in ev.headers]
                        self.seen_headers.append(hdrs)
                        auth = header_value(hdrs, ":authority") or ""
                        stream_auth[ev.stream_id] = auth
                        stream_bufs[ev.stream_id] = bytearray()
                        if auth == TLS_BUNDLE_AUTHORITY:
                            payload = json.dumps(
                                {"cert_pem": "CERT-PEM", "key_pem": "KEY-PEM"}
                            ).encode("utf-8")
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                            conn.send_data(ev.stream_id, payload, end_stream=True)
                        elif auth == "deny":
                            conn.send_headers(ev.stream_id, [(":status", "503")], end_stream=False)
                            conn.send_data(ev.stream_id, b"denied", end_stream=True)
                        elif auth == "padded":
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                            _spawn(_send_padded(ev.stream_id))
                        elif auth == "delayed":
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                            _spawn(_send_delayed_chunks(ev.stream_id))
                        elif auth == "reset":
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                            conn.reset_stream(ev.stream_id, error_code=ErrorCodes.INTERNAL_ERROR)
                        elif auth == "push_once":
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                            conn.send_data(ev.stream_id, b"from-remote", end_stream=False)
                        else:
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                    elif isinstance(ev, DataReceived):
                        conn.acknowledge_received_data(ev.flow_controlled_length, ev.stream_id)
                        if ev.data:
                            auth = stream_auth.get(ev.stream_id, "")
                            if auth == "docker":
                                stream_bufs[ev.stream_id].extend(ev.data)
                            elif auth == "echo":
                                conn.send_data(ev.stream_id, ev.data, end_stream=False)
                    elif isinstance(ev, StreamEnded):
                        auth = stream_auth.get(ev.stream_id, "")
                        if auth == "docker":
                            payload = bytes(stream_bufs.pop(ev.stream_id, bytearray()))
                            conn.send_data(ev.stream_id, payload, end_stream=True)
                        elif auth == "echo":
                            conn.send_data(ev.stream_id, b"", end_stream=True)
                    elif isinstance(ev, StreamReset):
                        self.seen_resets.append((ev.stream_id, int(ev.error_code)))
                    elif isinstance(ev, WindowUpdated):
                        window_event.set()
                await self._flush(conn, writer)
        except OSError:
            pass
        finally:
            for t in list(tasks):
                t.cancel()
            if tasks:
                await asyncio.gather(*tasks, return_exceptions=True)
            if not writer.is_closing():
                writer.close()


async def _read_all(stream: H2ConnectStream, cancel: CancelToken | None = None) -> bytes:
    parts: list[bytes] = []
    while True:
        chunk = await stream.read(cancel)
        if not chunk:
            return b"".join(parts)
        parts.append(chunk)


class _SpyLocalConn:
    """In-memory AsyncLocalConn for testing _ActiveConns and _relay_docker_conn edge cases."""

    def __init__(
        self,
        *,
        reads: list[bytes] | None = None,
        block_reads_until_close: bool = False,
        fail_write: Exception | None = None,
    ) -> None:
        self._reads = list(reads or [])
        self._block_reads = block_reads_until_close
        self._fail_write = fail_write
        self._closed_event = asyncio.Event()
        self.written: list[bytes] = []
        self.write_shutdown = False
        self.closed = False

    async def read(self, _size: int = 65536) -> bytes:
        if self._reads:
            return self._reads.pop(0)
        if self._block_reads:
            await self._closed_event.wait()
            return b""
        return b""

    async def write(self, data: bytes) -> None:
        if self._fail_write is not None:
            raise self._fail_write
        self.written.append(data)

    async def shutdown_write(self) -> None:
        self.write_shutdown = True

    async def close(self) -> None:
        self.closed = True
        self._closed_event.set()


class H2DockerTest(unittest.TestCase):
    def test_h2_padding_ack_and_clean_close_without_rst(self) -> None:
        async def _scenario() -> None:
            server = _ProgrammableH2Server()
            port = await server.start()
            pool = H2ConnectPool("127.0.0.1", port)
            cancel = CancelToken()
            try:
                # 1. >1 MiB padded transfer + empty padded frame must never stall flow control.
                padded = await pool.open_connect("padded", cancel)
                self.assertEqual(padded.status, 200)
                await padded.stream.end()
                body = await asyncio.wait_for(_read_all(padded.stream, cancel), timeout=5.0)
                self.assertEqual(len(body), 75 * 15000)
                self.assertEqual(server.padded_frames_sent, 75)
                assert pool._active is not None
                # Both directions sent END_STREAM -> stream removed from _streams automatically.
                self.assertNotIn(padded.stream.id, pool._active._streams)
                padded.stream.close()

                # 2. Clean bidirectional echo + close() sends no RST_STREAM.
                echo = await pool.open_connect("echo", cancel)
                await echo.stream.end(b"ok")
                self.assertEqual(await _read_all(echo.stream, cancel), b"ok")
                self.assertNotIn(echo.stream.id, pool._active._streams)
                echo.stream.close()

                # 3. Remote-closed 503 stream closed cleanly sends END_STREAM, not RST_STREAM.
                denied = await pool.open_connect("deny", cancel)
                self.assertEqual(denied.status, 503)
                self.assertEqual(await _read_all(denied.stream, cancel), b"denied")
                denied.stream.close()

                # Sync wire traffic with one more round trip before asserting zero resets.
                sync = await pool.open_connect("echo", cancel)
                await sync.stream.end(b"sync")
                self.assertEqual(await _read_all(sync.stream, cancel), b"sync")
                sync.stream.close()
                self.assertEqual(server.seen_resets, [])

                # 4. Abrupt close while remote is still open MUST send RST_STREAM(CANCEL).
                open_res = await pool.open_connect("open", cancel)
                open_res.stream.close()
                sync2 = await pool.open_connect("echo", cancel)
                await sync2.stream.end(b"sync2")
                self.assertEqual(await _read_all(sync2.stream, cancel), b"sync2")
                self.assertEqual(
                    server.seen_resets,
                    [(open_res.stream.id, int(ErrorCodes.CANCEL))],
                )
            finally:
                pool.close_all()
                await server.stop()

        run_poll(_scenario())

    def test_h2_stream_read_cancel_preserves_next_frame(self) -> None:
        async def _scenario() -> None:
            server = _ProgrammableH2Server()
            port = await server.start()
            pool = H2ConnectPool("127.0.0.1", port)
            cancel = CancelToken()
            try:
                res = await pool.open_connect("delayed", cancel)
                self.assertEqual(res.status, 200)

                # External task cancellation while read() is waiting.
                read_task = asyncio.create_task(res.stream.read(cancel))
                await asyncio.sleep(0.02)
                read_task.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await read_task

                # CancelToken cancellation while read() is waiting.
                sub_cancel = CancelToken()
                token_task = asyncio.create_task(res.stream.read(sub_cancel))
                await asyncio.sleep(0.02)
                sub_cancel.cancel("stop")
                with self.assertRaises(H2StreamError):
                    await token_task

                # Now release server frames: neither cancelled read may steal chunk-1 or chunk-2.
                server.release_delayed.set()
                first = await asyncio.wait_for(res.stream.read(cancel), timeout=2.0)
                second = await asyncio.wait_for(res.stream.read(cancel), timeout=2.0)
                eof = await asyncio.wait_for(res.stream.read(cancel), timeout=2.0)
                self.assertEqual(first, b"chunk-1")
                self.assertEqual(second, b"chunk-2")
                self.assertEqual(eof, b"")
                res.stream.close()
            finally:
                pool.close_all()
                await server.stop()

        run_poll(_scenario())

    def test_h2_pool_acquire_cancel_closes_abandoned_writer(self) -> None:
        async def _scenario() -> None:
            class _FakeWriter:
                def __init__(self) -> None:
                    self.closed = False

                def is_closing(self) -> bool:
                    return self.closed

                def close(self) -> None:
                    self.closed = True

            # 1. CancelToken fires on the same tick dial resolves -> writer must be closed.
            loop = asyncio.get_running_loop()
            fut1: asyncio.Future[tuple[object, _FakeWriter]] = loop.create_future()
            entered1 = asyncio.Event()
            w1 = _FakeWriter()

            async def _open1(_host: str, _port: int) -> tuple[object, _FakeWriter]:
                entered1.set()
                return await fut1

            pool = H2ConnectPool("127.0.0.1", 9999)
            cancel = CancelToken()
            with mock.patch("asyncio.open_connection", side_effect=_open1):
                t1 = asyncio.create_task(pool._acquire(cancel))
                await entered1.wait()
                cancel.cancel("same-tick")
                fut1.set_result((object(), w1))
                with self.assertRaises(RuntimeError):
                    await t1
                await asyncio.sleep(0)
                self.assertTrue(w1.closed)

            # 2. External task cancellation on the same tick dial resolves -> writer must be closed.
            fut2: asyncio.Future[tuple[object, _FakeWriter]] = loop.create_future()
            entered2 = asyncio.Event()
            w2 = _FakeWriter()

            async def _open2(_host: str, _port: int) -> tuple[object, _FakeWriter]:
                entered2.set()
                return await fut2

            with mock.patch("asyncio.open_connection", side_effect=_open2):
                t2 = asyncio.create_task(pool._acquire(None))
                await entered2.wait()
                fut2.set_result((object(), w2))
                t2.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await t2
                await asyncio.sleep(0)
                self.assertTrue(w2.closed)

        run_poll(_scenario())

    def test_docker_active_conns_closes_unstarted_worker_on_shutdown(self) -> None:
        async def _scenario() -> None:
            cancel = CancelToken()
            started = False

            async def _relay(_conn: object) -> None:
                nonlocal started
                started = True
                await asyncio.sleep(10)

            active = ActiveConns(cancel, _relay)
            conn1 = _SpyLocalConn()
            active.on_conn(conn1)
            # Shut down immediately BEFORE _worker gets its first event-loop turn.
            self.assertIn(conn1, active.conns)
            await active.shutdown()
            self.assertFalse(started)
            self.assertTrue(conn1.closed)
            self.assertEqual(len(active.conns), 0)
            self.assertEqual(len(active.tasks), 0)

            # Even when cancel is already set, on_conn followed by immediate shutdown closes conn.
            cancel.cancel("done")
            conn2 = _SpyLocalConn()
            active.on_conn(conn2)
            await active.shutdown()
            self.assertTrue(conn2.closed)
            self.assertEqual(len(active.conns), 0)

        run_poll(_scenario())

    def test_docker_relay_error_unblocks_local_and_preserves_half_close(self) -> None:
        async def _scenario() -> None:
            server = _ProgrammableH2Server()
            port = await server.start()
            pool = H2ConnectPool("127.0.0.1", port)
            forward = TunnelForward(AsyncAdbDevice("test", target=ROSETTA_APP_TARGET), port, pool)
            cancel = CancelToken()
            try:
                # 1. Remote RST_STREAM must close local and unblock blocked local.read().
                local_rst = _SpyLocalConn(block_reads_until_close=True)
                await asyncio.wait_for(
                    relay_docker_conn(local_rst, pool, forward, cancel, authority="reset"),
                    timeout=2.0,
                )
                self.assertTrue(local_rst.closed)

                # 2. local.write() error must close local and unblock blocked local.read().
                local_werr = _SpyLocalConn(
                    block_reads_until_close=True,
                    fail_write=BrokenPipeError("client gone"),
                )
                await asyncio.wait_for(
                    relay_docker_conn(local_werr, pool, forward, cancel, authority="push_once"),
                    timeout=2.0,
                )
                self.assertTrue(local_werr.closed)

                # 3. Normal unidirectional half-close: local sends EOF then receives full response.
                server.seen_resets.clear()
                local_ok = _SpyLocalConn(reads=[b"hello-docker"])
                await asyncio.wait_for(
                    relay_docker_conn(local_ok, pool, forward, cancel),
                    timeout=2.0,
                )
                self.assertEqual(b"".join(local_ok.written), b"hello-docker")
                self.assertTrue(local_ok.write_shutdown)
                self.assertTrue(local_ok.closed)

                # Sync to verify clean half-close emitted no RST_STREAM.
                sync = await pool.open_connect("echo", cancel)
                await sync.stream.end(b"ok")
                self.assertEqual(await _read_all(sync.stream, cancel), b"ok")
                self.assertEqual(server.seen_resets, [])
            finally:
                pool.close_all()
                await server.stop()

        run_poll(_scenario())

    def test_port_forward_stream_local_conn_half_close(self) -> None:
        async def _scenario() -> None:
            accepted: asyncio.Future[tuple[asyncio.StreamReader, asyncio.StreamWriter]] = (
                asyncio.get_running_loop().create_future()
            )
            srv = await asyncio.start_server(
                lambda r, w: accepted.set_result((r, w)) if not accepted.done() else None,
                "127.0.0.1",
                0,
            )
            assert srv.sockets
            tcp_port = int(srv.sockets[0].getsockname()[1])
            c_reader, c_writer = await asyncio.open_connection("127.0.0.1", tcp_port)
            s_reader, s_writer = await asyncio.wait_for(accepted, timeout=3.0)
            local = StreamLocalConn(s_reader, s_writer)
            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(
                        port_forward=edge_pb2.PortForward(container_id="pf", port=80)
                    ),
                    serial="test-dev",
                    token="22334455667788990011aabbccddeeff",
                    input_source=local,
                    write_stdout=local.write,
                    write_stderr=lambda _: None,
                    close_stdout=local.shutdown_write,
                )
            )
            session.mark_accepted()
            grpc_port = await session.start_server(0)
            channel = Channel("127.0.0.1", grpc_port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            cancel = CancelToken()
            try:
                async with stub.Attach.open(metadata=[("x-asl-token", session.token)]) as stream:
                    await stream.send_message(
                        edge_pb2.UpFrame(supervisor_connected=empty_pb2.Empty())
                    )
                    down = await stream.recv_message()
                    assert down is not None and down.WhichOneof("kind") == "start"

                    c_writer.write(b"ping")
                    await c_writer.drain()
                    c_writer.write_eof()

                    in_frame = await stream.recv_message()
                    assert in_frame is not None and in_frame.stdin == b"ping"
                    eof_frame = await stream.recv_message()
                    assert eof_frame is not None and eof_frame.WhichOneof("kind") == "stdin_eof"

                    await stream.send_message(edge_pb2.UpFrame(stdout=b"pong"))
                    await stream.send_message(edge_pb2.UpFrame(stdout_eof=empty_pb2.Empty()))
                    await stream.send_message(edge_pb2.UpFrame(exit=edge_pb2.Exit(code=0)))
                    await stream.end()

                self.assertEqual(await asyncio.wait_for(c_reader.read(), timeout=3.0), b"pong")
                self.assertEqual(await session.wait_finished(cancel), 0)
            finally:
                await local.close()
                c_writer.close()
                with contextlib.suppress(OSError):
                    await c_writer.wait_closed()
                channel.close()
                await session.stop_server()
                srv.close()
                await srv.wait_closed()

        run_poll(_scenario())
