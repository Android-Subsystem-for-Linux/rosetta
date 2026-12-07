"""EdgeSession gRPC loopback, Prometheus merging, and MetricServer HTTP loopback tests."""

from __future__ import annotations

import json
import queue
import re
import socket
import threading
import time
import unittest
from collections.abc import Sequence

from rosetta.runsc import runsc_pb2

from devtools_cli.adb import AttachOutcome
from devtools_cli.grpc import ATTACH_PATH, Code, MessageReader, TOKEN_HEADER, frame_message
from devtools_cli.h2_stream import H2Stream, HeaderList, header_value
from devtools_cli.h2_transport import H2ConnectionLoop
from devtools_cli.metrics import MetricServer, MetricServerConfig
from devtools_cli.platform_util import CancelToken
from devtools_cli.prometheus import (
    format_prometheus_text,
    merge_metric_families,
    parse_prometheus_text,
)
from devtools_cli.session import EdgeSession, EdgeSessionOptions


class _MockInput:
    def __init__(self) -> None:
        self._q: queue.Queue[bytes] = queue.Queue()

    def push(self, data: bytes) -> None:
        self._q.put(data)

    def close(self) -> None:
        self._q.put(b"")

    def read(self, _size: int) -> bytes:
        return self._q.get()


class _GrpcClient:
    def __init__(self, port: int, tokens: Sequence[str]) -> None:
        sock = socket.create_connection(("127.0.0.1", port), timeout=3.0)
        self.conn = H2ConnectionLoop(sock, is_server=False)
        req_headers: HeaderList = [
            (":method", "POST"),
            (":scheme", "http"),
            (":authority", f"127.0.0.1:{port}"),
            (":path", ATTACH_PATH),
            ("content-type", "application/grpc"),
            ("te", "trailers"),
            *[(TOKEN_HEADER, tok) for tok in tokens],
        ]
        self.stream: H2Stream = self.conn.request(req_headers, end_stream=False)
        self._reader = MessageReader()
        self._pending: list[runsc_pb2.DownFrame] = []

    def send_up(self, frame: runsc_pb2.UpFrame) -> None:
        self.stream.write(frame_message(frame.SerializeToString()))

    def end_up(self) -> None:
        self.stream.end()

    def recv_down(self) -> runsc_pb2.DownFrame | None:
        if self._pending:
            return self._pending.pop(0)
        while True:
            chunk = self.stream.read()
            if not chunk:
                return None
            for payload in self._reader.push(chunk):
                msg = runsc_pb2.DownFrame()
                msg.ParseFromString(payload)
                self._pending.append(msg)
            if self._pending:
                return self._pending.pop(0)

    def wait_grpc_status(self) -> int:
        headers, trailers = self.stream.wait_trailers()
        raw = header_value(trailers, "grpc-status")
        if raw is None:
            raw = header_value(headers, "grpc-status")
        return int(raw, 10) if raw is not None else -1

    def destroy(self) -> None:
        self.conn.close(graceful=False)


def _http_get(port: int, req_path: str) -> tuple[int, str]:
    with socket.create_connection(("127.0.0.1", port), timeout=3.0) as sock:
        req = f"GET {req_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        sock.sendall(req.encode("ascii"))
        chunks: list[bytes] = []
        while True:
            data = sock.recv(4096)
            if not data:
                break
            chunks.append(data)
    raw = b"".join(chunks).decode("utf-8", errors="replace")
    sep = raw.find("\r\n\r\n")
    head = raw[:sep] if sep >= 0 else raw
    body = raw[sep + 4 :] if sep >= 0 else ""
    m = re.match(r"^HTTP/1\.[01] (\d{3})", head)
    return (int(m.group(1), 10) if m else 0, body)


class SessionMetricsTest(unittest.TestCase):
    def test_edge_session_auth_conflict_stdio_and_attach_result(self) -> None:
        encoded_need = runsc_pb2.AttachResult(
            need_supervisor=runsc_pb2.AttachNeedSupervisor()
        ).SerializeToString()
        decoded_need = runsc_pb2.AttachResult()
        decoded_need.ParseFromString(encoded_need)
        self.assertEqual(decoded_need.WhichOneof("result"), "need_supervisor")

        stdout_chunks: list[bytes] = []
        stderr_chunks: list[bytes] = []
        stdout_closed = False
        mock_in = _MockInput()

        def _close_stdout() -> bool:
            nonlocal stdout_closed
            stdout_closed = True
            return True

        start = runsc_pb2.Start(state=runsc_pb2.ContainerRef(container_id="demo"))
        session = EdgeSession(
            EdgeSessionOptions(
                start=start,
                serial="test-dev",
                token="0123456789abcdef0123456789abcdef",
                input_source=mock_in,
                write_stdout=stdout_chunks.append,
                write_stderr=stderr_chunks.append,
                close_stdout=_close_stdout,
            )
        )
        port = session.start_server(0)
        cancel = CancelToken()
        try:
            # 1. Missing, wrong, and duplicate tokens return UNAUTHENTICATED.
            for bad_tokens in ([], ["wrong"], [session.token, session.token]):
                bad = _GrpcClient(port, bad_tokens)
                bad.end_up()
                self.assertEqual(bad.wait_grpc_status(), Code.UNAUTHENTICATED)
                bad.destroy()

            # 2. Active unaccepted stream rejects concurrent second stream with ABORTED.
            client = _GrpcClient(port, [session.token])
            client.send_up(
                runsc_pb2.UpFrame(supervisor_connected=runsc_pb2.SupervisorConnected())
            )
            time.sleep(0.05)

            dup = _GrpcClient(port, [session.token])
            dup.end_up()
            self.assertEqual(dup.wait_grpc_status(), Code.ABORTED)
            dup.destroy()

            # 3. After mark_accepted(), server delivers Start; late stream gets ALREADY_EXISTS.
            session.mark_accepted()
            start_down = client.recv_down()
            assert start_down is not None
            self.assertEqual(start_down.WhichOneof("kind"), "start")
            self.assertEqual(start_down.start.WhichOneof("command"), "state")
            self.assertEqual(start_down.start.state.container_id, "demo")

            late = _GrpcClient(port, [session.token])
            late.end_up()
            self.assertEqual(late.wait_grpc_status(), Code.ALREADY_EXISTS)
            late.destroy()

            # Binary stdin with NUL bytes + EOF
            bin_in = bytes([0x00, 0x01, 0xFF, 0x7F])
            mock_in.push(bin_in)
            mock_in.close()

            stdin_frame = client.recv_down()
            assert stdin_frame is not None
            self.assertEqual(stdin_frame.WhichOneof("kind"), "stdin")
            self.assertEqual(stdin_frame.stdin, bin_in)
            eof_frame = client.recv_down()
            assert eof_frame is not None
            self.assertEqual(eof_frame.WhichOneof("kind"), "stdin_eof")

            # Binary stdout + stdout_eof + stderr + Exit(42)
            client.send_up(runsc_pb2.UpFrame(stdout=bytes([0, 9, 255])))
            client.send_up(runsc_pb2.UpFrame(stdout_eof=True))
            client.send_up(runsc_pb2.UpFrame(stderr=b"warn\n"))
            client.send_up(runsc_pb2.UpFrame(exit=runsc_pb2.Exit(code=42)))
            client.end_up()

            exit_code = session.wait_finished(cancel)
            self.assertEqual(exit_code, 42)
            self.assertEqual(client.wait_grpc_status(), Code.OK)
            self.assertEqual(b"".join(stdout_chunks), bytes([0, 9, 255]))
            self.assertTrue(stdout_closed)
            self.assertEqual(b"".join(stderr_chunks), b"warn\n")
            client.destroy()
        finally:
            session.stop_server(graceful=False)

    def test_edge_session_rejects_exit_zero_after_error(self) -> None:
        session = EdgeSession(
            EdgeSessionOptions(
                start=runsc_pb2.Start(state=runsc_pb2.ContainerRef(container_id="err")),
                serial="test-dev",
                token="abcdef0123456789abcdef0123456789",
                input_source=None,
                write_stdout=lambda _: None,
                write_stderr=lambda _: None,
            )
        )
        session.mark_accepted()
        port = session.start_server(0)
        cancel = CancelToken()
        try:
            client = _GrpcClient(port, [session.token])
            client.send_up(runsc_pb2.UpFrame(error=runsc_pb2.EdgeError(message="boom")))
            client.send_up(runsc_pb2.UpFrame(exit=runsc_pb2.Exit(code=0)))
            client.end_up()

            self.assertEqual(session.wait_finished(cancel), 1)
            self.assertEqual(client.wait_grpc_status(), Code.INVALID_ARGUMENT)
            client.destroy()
        finally:
            session.stop_server(graceful=False)

    def test_edge_session_peer_tcp_fin_after_start_exits_nonzero(self) -> None:
        stderr_chunks: list[bytes] = []
        session = EdgeSession(
            EdgeSessionOptions(
                start=runsc_pb2.Start(state=runsc_pb2.ContainerRef(container_id="fin")),
                serial="test-dev",
                token="fedcba9876543210fedcba9876543210",
                input_source=None,
                write_stdout=lambda _: None,
                write_stderr=stderr_chunks.append,
            )
        )
        session.mark_accepted()
        port = session.start_server(0)
        cancel = CancelToken()
        try:
            client = _GrpcClient(port, [session.token])
            client.send_up(
                runsc_pb2.UpFrame(supervisor_connected=runsc_pb2.SupervisorConnected())
            )
            start_down = client.recv_down()
            assert start_down is not None
            self.assertEqual(start_down.WhichOneof("kind"), "start")

            # Simulate remote SIGKILL: abrupt TCP close without END_STREAM or Exit.
            client.destroy()
            self.assertEqual(session.wait_finished(cancel), 1)
            self.assertIn("runsc 接入流中断", b"".join(stderr_chunks).decode("utf-8"))
        finally:
            session.stop_server(graceful=False)

    def test_edge_session_need_supervisor_bootstrap_retry(self) -> None:
        outcomes_list: list[AttachOutcome] = ["need_supervisor", "need_supervisor", "accepted"]
        outcomes = iter(outcomes_list)
        fgs_calls: list[int] = []
        session = EdgeSession(
            EdgeSessionOptions(
                start=runsc_pb2.Start(state=runsc_pb2.ContainerRef(container_id="boot")),
                serial="test-dev",
                token="00112233445566778899aabbccddeeff",
                input_source=None,
                write_stdout=lambda _: None,
                write_stderr=lambda _: None,
                start_supervisor=lambda _c: fgs_calls.append(1),
            )
        )

        def _fake_attach(token: str, cancel: CancelToken | None = None) -> AttachOutcome:
            del token, cancel
            return next(outcomes)

        session._bridge.attach = _fake_attach  # type: ignore[method-assign]
        cancel = CancelToken()
        session._attach_with_bootstrap(cancel)
        self.assertEqual(len(fgs_calls), 2)

    def test_prometheus_parse_merge_conflict_and_sort(self) -> None:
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
            )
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
            )
        )
        merge_metric_families(snap1, snap2)
        formatted = format_prometheus_text(snap1)
        self.assertLess(
            formatted.index("# HELP runsc_alpha Alpha counter"),
            formatted.index("# HELP runsc_lat Latency histogram"),
        )
        self.assertIn('runsc_lat_bucket{id="b",le="1"} 5', formatted)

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
        hold_export = threading.Event()
        entered_export = threading.Event()
        block_once = [False]

        def _query(start: runsc_pb2.Start, _cancel: CancelToken) -> bytes:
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
                    hold_export.wait(timeout=5.0)
                cid = start.export_metrics.container_id
                flt = start.export_metrics.filter
                return (
                    f'# HELP runsc_up Up\n# TYPE runsc_up gauge\n'
                    f'runsc_up{{id="{cid}",f="{flt}"}} 1\n'
                ).encode("utf-8")
            raise RuntimeError("unexpected command")

        server = MetricServer(MetricServerConfig("127.0.0.1:0", "runsc_"), "dev", _query)
        cancel = CancelToken()
        url = server.start(cancel)
        m = re.search(r":(\d+)/metrics$", url)
        assert m is not None
        port = int(m.group(1), 10)

        try:
            status, body = _http_get(port, "/metrics?runsc-sandbox-metrics-filter=up.*")
            self.assertEqual(status, 200)
            self.assertIn('id="c1",f="up.*"', body)
            self.assertIn('id="c3",f="up.*"', body)
            self.assertNotIn('id="c2"', body)

            bad_status, _ = _http_get(port, "/metrics?runsc-sandbox-metrics-filter=%5B")
            self.assertEqual(bad_status, 400)

            not_found, _ = _http_get(port, "/other")
            self.assertEqual(not_found, 404)

            # Concurrent scrape returns 503.
            block_once[0] = True
            first_result: list[tuple[int, str]] = []
            t = threading.Thread(
                target=lambda: first_result.append(_http_get(port, "/metrics")),
                daemon=True,
            )
            t.start()
            self.assertTrue(entered_export.wait(timeout=3.0))
            second_status, _ = _http_get(port, "/metrics")
            self.assertEqual(second_status, 503)
            hold_export.set()
            t.join(timeout=3.0)
            self.assertEqual(first_result[0][0], 200)
        finally:
            cancel.cancel("test done")
            server.close()
