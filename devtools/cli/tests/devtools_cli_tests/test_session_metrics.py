"""EdgeSession grpclib DevToolsEdgeStub loopback, Prometheus client merge, and MetricServer tests."""

from __future__ import annotations

import asyncio
import json
import os
import re
import unittest
from collections.abc import Coroutine
from typing import TypeVar
from unittest import mock

from google.protobuf import empty_pb2
from grpclib.client import Channel
from grpclib.const import Status
from grpclib.exceptions import GRPCError
from rosetta.devtools import edge_grpc, edge_pb2

from devtools_cli.adb import parse_attach_result
from devtools_cli.commands.runsc import _AsyncStdinInput
from devtools_cli.metrics import MetricServer, MetricServerConfig
from devtools_cli.platform_util import CancelToken, new_poll_event_loop
from devtools_cli.prometheus import (
    format_prometheus_text,
    merge_metric_families,
    parse_prometheus_text,
)
from devtools_cli.session import EdgeSession, EdgeSessionOptions

_T = TypeVar("_T")


def _run_poll(coro: Coroutine[object, object, _T]) -> _T:
    loop = new_poll_event_loop()
    asyncio.set_event_loop(loop)
    try:
        return loop.run_until_complete(coro)
    finally:
        pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
        for task in pending:
            task.cancel()
        if pending:
            loop.run_until_complete(asyncio.gather(*pending, return_exceptions=True))
        loop.close()


class _AsyncMockInput:
    def __init__(self) -> None:
        self._q: asyncio.Queue[bytes] = asyncio.Queue()
        self.closed = False

    def push(self, data: bytes) -> None:
        self._q.put_nowait(data)

    def close(self) -> None:
        self.closed = True
        self._q.put_nowait(b"")

    async def read(self, _size: int) -> bytes:
        return await self._q.get()


async def _http_get(port: int, req_path: str) -> tuple[int, str]:
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    try:
        req = f"GET {req_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        writer.write(req.encode("ascii"))
        await writer.drain()
        raw_bytes = await reader.read()
    finally:
        writer.close()
        try:
            await writer.wait_closed()
        except OSError:
            pass
    raw = raw_bytes.decode("utf-8", errors="replace")
    sep = raw.find("\r\n\r\n")
    head = raw[:sep] if sep >= 0 else raw
    body = raw[sep + 4 :] if sep >= 0 else ""
    m = re.match(r"^HTTP/1\.[01] (\d{3})", head)
    return (int(m.group(1), 10) if m else 0, body)


class SessionMetricsTest(unittest.TestCase):
    def test_edge_session_auth_conflict_stdio_via_runsc_edge_stub(self) -> None:
        async def _scenario() -> None:
            encoded_ok = edge_pb2.AttachResult(
                accepted=empty_pb2.Empty()
            ).SerializeToString()
            parse_attach_result(encoded_ok)

            stdout_chunks: list[bytes] = []
            stderr_chunks: list[bytes] = []
            stdout_closed = False
            start_calls: list[int] = []
            mock_in = _AsyncMockInput()

            async def _fake_start(_c: CancelToken) -> None:
                start_calls.append(1)

            def _close_stdout() -> None:
                nonlocal stdout_closed
                stdout_closed = True

            start = edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="demo"))
            session = EdgeSession(
                EdgeSessionOptions(
                    start=start,
                    serial="test-dev",
                    token="0123456789abcdef0123456789abcdef",
                    input_source=mock_in,
                    write_stdout=stdout_chunks.append,
                    write_stderr=stderr_chunks.append,
                    close_stdout=_close_stdout,
                    start_supervisor=_fake_start,
                )
            )
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                # 1. Missing, wrong, and duplicate tokens return UNAUTHENTICATED.
                bad_cases: list[list[tuple[str, str]]] = [
                    [],
                    [("x-rosetta-token", "wrong")],
                    [("x-rosetta-token", session.token), ("x-rosetta-token", session.token)],
                ]
                for meta in bad_cases:
                    with self.assertRaises(GRPCError) as ctx_err:
                        async with stub.Attach.open(metadata=meta) as bad_stream:
                            await bad_stream.send_request(end=True)
                            await bad_stream.recv_message()
                    self.assertEqual(ctx_err.exception.status, Status.UNAUTHENTICATED)

                # 2. Cold-start StartSupervisor -> SupervisorStartResult, plus concurrent ABORTED.
                async with stub.Attach.open(
                    metadata=[("x-rosetta-token", session.token)]
                ) as stream:
                    await stream.send_message(
                        edge_pb2.UpFrame(start_supervisor=empty_pb2.Empty())
                    )
                    start_reply = await stream.recv_message()
                    assert start_reply is not None
                    self.assertEqual(start_reply.WhichOneof("kind"), "supervisor_start_result")
                    self.assertEqual(
                        start_reply.supervisor_start_result.WhichOneof("result"), "ok"
                    )
                    self.assertEqual(start_reply.supervisor_start_result.error, "")
                    self.assertEqual(len(start_calls), 1)

                    await stream.send_message(
                        edge_pb2.UpFrame(supervisor_connected=empty_pb2.Empty())
                    )
                    await asyncio.sleep(0.05)

                    with self.assertRaises(GRPCError) as dup_err:
                        async with stub.Attach.open(
                            metadata=[("x-rosetta-token", session.token)]
                        ) as dup_stream:
                            await dup_stream.send_request(end=True)
                            await dup_stream.recv_message()
                    self.assertEqual(dup_err.exception.status, Status.ABORTED)

                    # 3. After mark_accepted(), server sends Start; late stream gets ALREADY_EXISTS.
                    session.mark_accepted()
                    start_down = await stream.recv_message()
                    assert start_down is not None
                    self.assertEqual(start_down.WhichOneof("kind"), "start")
                    self.assertEqual(start_down.start.WhichOneof("command"), "state")
                    self.assertEqual(start_down.start.state.container_id, "demo")

                    with self.assertRaises(GRPCError) as late_err:
                        async with stub.Attach.open(
                            metadata=[("x-rosetta-token", session.token)]
                        ) as late_stream:
                            await late_stream.send_request(end=True)
                            await late_stream.recv_message()
                    self.assertEqual(late_err.exception.status, Status.ALREADY_EXISTS)

                    # Binary stdin with NUL bytes + EOF
                    bin_in = bytes([0x00, 0x01, 0xFF, 0x7F])
                    mock_in.push(bin_in)
                    mock_in.close()

                    stdin_frame = await stream.recv_message()
                    assert stdin_frame is not None
                    self.assertEqual(stdin_frame.WhichOneof("kind"), "stdin")
                    self.assertEqual(stdin_frame.stdin, bin_in)
                    eof_frame = await stream.recv_message()
                    assert eof_frame is not None
                    self.assertEqual(eof_frame.WhichOneof("kind"), "stdin_eof")

                    # Binary stdout + stdout_eof + stderr + Exit(42)
                    await stream.send_message(edge_pb2.UpFrame(stdout=bytes([0, 9, 255])))
                    await stream.send_message(edge_pb2.UpFrame(stdout_eof=empty_pb2.Empty()))
                    await stream.send_message(edge_pb2.UpFrame(stderr=b"warn\n"))
                    await stream.send_message(edge_pb2.UpFrame(exit=edge_pb2.Exit(code=42)))
                    await stream.end()
                    self.assertIsNone(await stream.recv_message())

                exit_code = await session.wait_finished(cancel)
                self.assertEqual(exit_code, 42)
                self.assertEqual(b"".join(stdout_chunks), bytes([0, 9, 255]))
                self.assertTrue(stdout_closed)
                self.assertEqual(b"".join(stderr_chunks), b"warn\n")
            finally:
                channel.close()
                await session.stop_server()

        _run_poll(_scenario())

    def test_edge_session_rejects_exit_zero_after_error(self) -> None:
        async def _scenario() -> None:
            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="err")),
                    serial="test-dev",
                    token="abcdef0123456789abcdef0123456789",
                    input_source=None,
                    write_stdout=lambda _: None,
                    write_stderr=lambda _: None,
                )
            )
            session.mark_accepted()
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                with self.assertRaises(GRPCError) as ctx_err:
                    async with stub.Attach.open(
                        metadata=[("x-rosetta-token", session.token)]
                    ) as stream:
                        await stream.send_message(
                            edge_pb2.UpFrame(error=edge_pb2.EdgeError(message="boom"))
                        )
                        await stream.send_message(edge_pb2.UpFrame(exit=edge_pb2.Exit(code=0)))
                        await stream.end()
                        await stream.recv_message()
                self.assertEqual(ctx_err.exception.status, Status.INVALID_ARGUMENT)
                self.assertEqual(await session.wait_finished(cancel), 1)
            finally:
                channel.close()
                await session.stop_server()

        _run_poll(_scenario())

    def test_edge_session_peer_tcp_fin_after_start_exits_nonzero(self) -> None:
        async def _scenario() -> None:
            stderr_chunks: list[bytes] = []
            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="fin")),
                    serial="test-dev",
                    token="fedcba9876543210fedcba9876543210",
                    input_source=None,
                    write_stdout=lambda _: None,
                    write_stderr=stderr_chunks.append,
                )
            )
            session.mark_accepted()
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                async with stub.Attach.open(
                    metadata=[("x-rosetta-token", session.token)]
                ) as stream:
                    await stream.send_message(
                        edge_pb2.UpFrame(supervisor_connected=empty_pb2.Empty())
                    )
                    start_down = await stream.recv_message()
                    assert start_down is not None
                    self.assertEqual(start_down.WhichOneof("kind"), "start")
                    # Simulate remote SIGKILL: abrupt TCP close without END_STREAM or Exit.
                    channel.close()
                    break_wait = await asyncio.wait_for(session.wait_finished(cancel), timeout=3.0)
                    self.assertEqual(break_wait, 1)
                    self.assertIn("runsc 接入流中断", b"".join(stderr_chunks).decode("utf-8"))
                    return
            except Exception:
                # Exiting the stream context after channel.close() may raise StreamTerminatedError.
                self.assertEqual(await asyncio.wait_for(session.wait_finished(cancel), timeout=3.0), 1)
                self.assertIn("runsc 接入流中断", b"".join(stderr_chunks).decode("utf-8"))
            finally:
                channel.close()
                await session.stop_server()

        _run_poll(_scenario())

    def test_edge_session_start_supervisor_failure_and_rejection_guard(self) -> None:
        async def _scenario() -> None:
            async def _failing_start(_c: CancelToken) -> None:
                raise RuntimeError("FGS start denied")

            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="boot")),
                    serial="test-dev",
                    token="00112233445566778899aabbccddeeff",
                    input_source=None,
                    write_stdout=lambda _: None,
                    write_stderr=lambda _: None,
                    start_supervisor=_failing_start,
                )
            )
            session.mark_accepted()
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                with self.assertRaises(GRPCError) as ctx_err:
                    async with stub.Attach.open(
                        metadata=[("x-rosetta-token", session.token)]
                    ) as stream:
                        await stream.send_message(
                            edge_pb2.UpFrame(start_supervisor=empty_pb2.Empty())
                        )
                        reply = await stream.recv_message()
                        assert reply is not None
                        self.assertEqual(reply.WhichOneof("kind"), "supervisor_start_result")
                        self.assertEqual(reply.supervisor_start_result.WhichOneof("result"), "error")
                        self.assertIn("FGS start denied", reply.supervisor_start_result.error)
                        # After start failure, SupervisorConnected must be rejected.
                        await stream.send_message(
                            edge_pb2.UpFrame(supervisor_connected=empty_pb2.Empty())
                        )
                        await stream.end()
                        await stream.recv_message()
                self.assertEqual(ctx_err.exception.status, Status.INVALID_ARGUMENT)
                self.assertEqual(await session.wait_finished(cancel), 1)
            finally:
                channel.close()
                await session.stop_server()

        _run_poll(_scenario())

    def test_edge_session_start_rejected_eof_is_terminal(self) -> None:
        async def _scenario() -> None:
            async def _failing_start(_c: CancelToken) -> None:
                raise RuntimeError("FGS start denied")

            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="boot-eof")),
                    serial="test-dev",
                    token="11223344556677889900aabbccddeeff",
                    input_source=None,
                    write_stdout=lambda _: None,
                    write_stderr=lambda _: None,
                    start_supervisor=_failing_start,
                )
            )
            session.mark_accepted()
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                with self.assertRaises(GRPCError) as ctx_err:
                    async with stub.Attach.open(
                        metadata=[("x-rosetta-token", session.token)]
                    ) as stream:
                        await stream.send_message(
                            edge_pb2.UpFrame(start_supervisor=empty_pb2.Empty())
                        )
                        reply = await stream.recv_message()
                        assert reply is not None
                        self.assertEqual(reply.supervisor_start_result.WhichOneof("result"), "error")
                        await stream.end()
                        await stream.recv_message()
                self.assertEqual(ctx_err.exception.status, Status.UNAVAILABLE)
                self.assertEqual(
                    await asyncio.wait_for(session.wait_finished(cancel), timeout=3.0),
                    1,
                )
                self.assertTrue(session._terminal)
                self.assertFalse(session._retry_pending)
            finally:
                channel.close()
                await session.stop_server()

        _run_poll(_scenario())

    def test_edge_session_run_closes_input_source_on_early_failure(self) -> None:
        async def _scenario() -> None:
            mock_in = _AsyncMockInput()
            session = EdgeSession(
                EdgeSessionOptions(
                    start=edge_pb2.Start(state=edge_pb2.ContainerRef(container_id="fail")),
                    serial="test-dev",
                    input_source=mock_in,
                    write_stdout=lambda _: None,
                    write_stderr=lambda _: None,
                )
            )
            with mock.patch.object(session, "start_server", side_effect=OSError("bind failed")):
                with self.assertRaises(OSError):
                    await session.run(CancelToken())
            self.assertTrue(mock_in.closed)

        _run_poll(_scenario())

    def test_async_stdin_input_lazy_start_and_closed_loop_enqueue(self) -> None:
        async def _scenario() -> _AsyncStdinInput:
            unused = _AsyncStdinInput()
            self.assertFalse(unused._started)
            self.assertEqual(unused._wake_r, -1)
            unused.close()
            self.assertFalse(unused._started)
            self.assertEqual(await unused.read(64), b"")

            r_fd, w_fd = os.pipe()
            inp = _AsyncStdinInput(fd=r_fd)
            try:
                self.assertFalse(inp._started)
                os.write(w_fd, b"stdin-data")
                os.close(w_fd)
                w_fd = -1
                self.assertEqual(await asyncio.wait_for(inp.read(64), timeout=3.0), b"stdin-data")
                self.assertTrue(inp._started)
                self.assertEqual(await asyncio.wait_for(inp.read(64), timeout=3.0), b"")
                inp.close()
                if inp._thread is not None:
                    inp._thread.join(timeout=3.0)
                    self.assertFalse(inp._thread.is_alive())
            finally:
                if w_fd >= 0:
                    os.close(w_fd)
                os.close(r_fd)
            return inp

        started_inp = _run_poll(_scenario())
        # Event loop is now closed; _enqueue must swallow RuntimeError cleanly.
        started_inp._enqueue(b"late")

    def test_prometheus_client_parse_merge_conflict_and_sort(self) -> None:
        snap1 = parse_prometheus_text(
            "\n".join(
                [
                    "# HELP runsc_lat Latency histogram",
                    "# TYPE runsc_lat histogram",
                    'runsc_lat_bucket{id="a",le="1",msg="he\\"llo"} 3',
                    'runsc_lat_sum{id="a"} 2.5',
                    'runsc_lat_count{id="a"} 3',
                    "# HELP runsc_alpha Alpha counter",
                    "# TYPE runsc_alpha counter",
                    'runsc_alpha{id="a"} 1',
                ]
            ),
            sandbox="a",
        )
        snap2 = parse_prometheus_text(
            "\n".join(
                [
                    "# HELP runsc_lat Latency histogram",
                    "# TYPE runsc_lat histogram",
                    'runsc_lat_bucket{id="b",le="1"} 5',
                    'runsc_lat_sum{id="b"} 4.0',
                    'runsc_lat_count{id="b"} 5',
                ]
            ),
            sandbox="b",
        )
        merge_metric_families(snap1, snap2)
        formatted = format_prometheus_text(snap1)
        self.assertLess(
            formatted.index("# HELP runsc_alpha Alpha counter"),
            formatted.index("# HELP runsc_lat Latency histogram"),
        )
        self.assertIn('runsc_lat_bucket{id="b",le="1",sandbox="b"} 5', formatted)
        self.assertIn('runsc_alpha{id="a",sandbox="a"} 1', formatted)

        with self.assertRaises(ValueError):
            parse_prometheus_text("not a valid metric")
        with self.assertRaises(ValueError):
            merge_metric_families(
                snap1,
                parse_prometheus_text(
                    "# HELP runsc_alpha Different help\n# TYPE runsc_alpha counter\nrunsc_alpha 2\n"
                ),
            )

    def test_metric_server_http_loopback(self) -> None:
        async def _scenario() -> None:
            hold_export = asyncio.Event()
            entered_export = asyncio.Event()
            block_once = [False]

            async def _query(start: edge_pb2.Start, _cancel: CancelToken) -> bytes:
                cmd = start.WhichOneof("command")
                if cmd == "list_containers":
                    return json.dumps(
                        [
                            {"id": "c1", "status": "running"},
                            {"id": "c2", "status": "stopped"},
                            {"id": "c3", "status": "paused"},
                        ]
                    ).encode("utf-8")
                if cmd == "export_metrics":
                    if block_once[0]:
                        block_once[0] = False
                        entered_export.set()
                        await asyncio.wait_for(hold_export.wait(), timeout=5.0)
                    cid = start.export_metrics.container_id
                    flt = start.export_metrics.filter
                    return (
                        f'# HELP runsc_up Up\n# TYPE runsc_up gauge\n'
                        f'runsc_up{{id="{cid}",f="{flt}"}} 1\n'
                    ).encode("utf-8")
                raise RuntimeError("unexpected command")

            server = MetricServer(MetricServerConfig("127.0.0.1:0", "runsc_"), "dev", _query)
            cancel = CancelToken()
            url = await server.start(cancel)
            m = re.search(r":(\d+)/metrics$", url)
            assert m is not None
            port = int(m.group(1), 10)

            try:
                status, body = await _http_get(port, "/metrics?runsc-sandbox-metrics-filter=up.*")
                self.assertEqual(status, 200)
                self.assertIn('id="c1",f="up.*"', body)
                self.assertIn('id="c3",f="up.*"', body)
                self.assertNotIn('id="c2"', body)

                bad_status, _ = await _http_get(port, "/metrics?runsc-sandbox-metrics-filter=%5B")
                self.assertEqual(bad_status, 400)

                not_found, _ = await _http_get(port, "/other")
                self.assertEqual(not_found, 404)

                # Concurrent scrape returns 503.
                block_once[0] = True
                first_task = asyncio.create_task(_http_get(port, "/metrics"))
                await asyncio.wait_for(entered_export.wait(), timeout=3.0)
                second_status, _ = await _http_get(port, "/metrics")
                self.assertEqual(second_status, 503)
                hold_export.set()
                first_status, _ = await first_task
                self.assertEqual(first_status, 200)
            finally:
                cancel.cancel("test done")
                await server.close()

        _run_poll(_scenario())

    def test_edge_session_display_open_and_close(self) -> None:
        async def _round_trip(start: edge_pb2.Start) -> edge_pb2.Start:
            session = EdgeSession(
                EdgeSessionOptions(
                    start=start,
                    serial="test-dev",
                    token="11223344556677889900aabbccddeeff",
                    input_source=None,
                    write_stdout=lambda _: None,
                    write_stderr=lambda _: None,
                )
            )
            session.mark_accepted()
            port = await session.start_server(0)
            cancel = CancelToken()
            channel = Channel("127.0.0.1", port)
            stub = edge_grpc.DevToolsEdgeStub(channel)
            try:
                async with stub.Attach.open(
                    metadata=[("x-rosetta-token", session.token)]
                ) as stream:
                    await stream.send_message(
                        edge_pb2.UpFrame(supervisor_connected=empty_pb2.Empty())
                    )
                    down = await stream.recv_message()
                    assert down is not None
                    self.assertEqual(down.WhichOneof("kind"), "start")
                    received = down.start
                    await stream.send_message(edge_pb2.UpFrame(exit=edge_pb2.Exit(code=0)))
                    await stream.end()
                self.assertEqual(await session.wait_finished(cancel), 0)
                return received
            finally:
                channel.close()
                await session.stop_server()

        async def _scenario() -> None:
            open_received = await _round_trip(
                edge_pb2.Start(
                    display=edge_pb2.Display(
                        open=edge_pb2.DisplayOpen(
                            container_id="cid-9",
                            container_name="desktop",
                        )
                    )
                )
            )
            self.assertEqual(open_received.WhichOneof("command"), "display")
            self.assertEqual(open_received.display.WhichOneof("operation"), "open")
            self.assertEqual(open_received.display.open.container_id, "cid-9")
            self.assertEqual(open_received.display.open.container_name, "desktop")

            close_received = await _round_trip(
                edge_pb2.Start(display=edge_pb2.Display(close=empty_pb2.Empty()))
            )
            self.assertEqual(close_received.WhichOneof("command"), "display")
            self.assertEqual(close_received.display.WhichOneof("operation"), "close")

        _run_poll(_scenario())
