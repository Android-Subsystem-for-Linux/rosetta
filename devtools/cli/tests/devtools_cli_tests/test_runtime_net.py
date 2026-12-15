"""Asyncio PollSelector, Unix listener, subprocess, SIGINT, H2ConnectPool, and Win32 ABI tests."""

from __future__ import annotations

import asyncio
import ctypes
import errno
import os
import socket
import tempfile
import threading
import unittest
from collections.abc import Coroutine
from typing import TypeVar

from h2.config import H2Configuration
from h2.connection import H2Connection
from h2.events import DataReceived, RequestReceived, StreamEnded

from devtools_cli.h2_connect import H2ConnectPool, H2ConnectStream, HeaderList, header_value
from devtools_cli.net_addr import listen_tcp_socket, listen_unix_socket, remove_unix_socket
from devtools_cli.npipe_win import OVERLAPPED, SECURITY_ATTRIBUTES, _utf16z
from devtools_cli.platform_util import (
    CancelToken,
    install_cancel_signals,
    is_windows,
    new_poll_event_loop,
)
from devtools_cli.subprocess_util import exec_file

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


async def _read_all_stream(stream: H2ConnectStream, cancel: CancelToken) -> bytes:
    chunks: list[bytes] = []
    while True:
        chunk = await stream.read(cancel)
        if not chunk:
            return b"".join(chunks)
        chunks.append(chunk)


class _MiniH2ConnectEchoServer:
    """Minimal asyncio h2 server verifying RFC 9113 §8.5 CONNECT headers and half-close echo."""

    def __init__(self) -> None:
        self.seen_headers: list[HeaderList] = []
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
            try:
                await asyncio.wait_for(self._server.wait_closed(), timeout=0.5)
            except TimeoutError:
                pass

    async def _handle(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
    ) -> None:
        conn = H2Connection(config=H2Configuration(client_side=False, header_encoding="utf-8"))
        conn.initiate_connection()
        writer.write(conn.data_to_send())
        await writer.drain()
        try:
            while True:
                data = await reader.read(65536)
                if not data:
                    return
                for ev in conn.receive_data(data):
                    if isinstance(ev, RequestReceived):
                        hdrs: HeaderList = [
                            (str(k), str(v))
                            for k, v in ev.headers
                        ]
                        self.seen_headers.append(hdrs)
                        auth = header_value(hdrs, ":authority")
                        if auth == "deny":
                            conn.send_headers(ev.stream_id, [(":status", "503")], end_stream=False)
                            conn.send_data(ev.stream_id, b"dockerd unavailable", end_stream=True)
                        else:
                            conn.send_headers(ev.stream_id, [(":status", "200")], end_stream=False)
                    elif isinstance(ev, DataReceived):
                        conn.acknowledge_received_data(ev.flow_controlled_length, ev.stream_id)
                        if ev.data:
                            conn.send_data(ev.stream_id, ev.data, end_stream=False)
                    elif isinstance(ev, StreamEnded):
                        conn.send_data(ev.stream_id, b"", end_stream=True)
                out = conn.data_to_send()
                if out:
                    writer.write(out)
                    await writer.drain()
        except OSError:
            pass
        finally:
            if not writer.is_closing():
                writer.close()


class RuntimeNetTest(unittest.TestCase):
    def test_tcp_loopback_slice(self) -> None:
        srv, _, port = listen_tcp_socket("127.0.0.1", 0)
        srv.setblocking(True)
        received: list[bytes] = []

        def _accept() -> None:
            conn, _ = srv.accept()
            with conn:
                buf = bytearray()
                while True:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    buf.extend(chunk)
                received.append(bytes(buf))

        t = threading.Thread(target=_accept, daemon=True)
        t.start()
        try:
            backing = b"PREFIX__HELLO_SUBARRAY__SUFFIX"
            view = memoryview(backing)[8:22]
            with socket.create_connection(("127.0.0.1", port), timeout=3.0) as client:
                client.sendall(view)
                client.shutdown(socket.SHUT_WR)
            t.join(timeout=3.0)
            self.assertEqual(received, [b"HELLO_SUBARRAY"])
        finally:
            srv.close()

    def test_unix_socket_parent_mode_stale_cleanup_and_regular_file_protection(self) -> None:
        if is_windows():
            return
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="dt-u-") as tmp:
            sock_path = os.path.join(tmp, "nested", "docker.sock")
            srv = listen_unix_socket(sock_path)
            srv.setblocking(True)
            try:
                parent_mode = os.stat(os.path.dirname(sock_path)).st_mode & 0o777
                self.assertEqual(parent_mode, 0o700)

                def _serve_one() -> None:
                    conn, _ = srv.accept()
                    with conn:
                        conn.sendall(b"pong")
                        conn.shutdown(socket.SHUT_WR)

                t = threading.Thread(target=_serve_one, daemon=True)
                t.start()
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as cli:
                    cli.settimeout(3.0)
                    cli.connect(sock_path)
                    data = cli.recv(64)
                    self.assertEqual(data, b"pong")
                t.join(timeout=3.0)

                # Live listener must not be unlinked or hijacked by a second bind.
                with self.assertRaises(OSError) as live_ctx:
                    listen_unix_socket(sock_path)
                self.assertEqual(live_ctx.exception.errno, errno.EADDRINUSE)
            finally:
                srv.close()
                # Stale socket left after close without unlink is cleanly replaced.
                replaced = listen_unix_socket(sock_path)
                replaced.close()
                remove_unix_socket(sock_path)

            regular = os.path.join(tmp, "not-a-socket")
            with open(regular, "w", encoding="utf-8") as f:
                f.write("keep-me")
            with self.assertRaises(OSError):
                listen_unix_socket(regular)
            with open(regular, "r", encoding="utf-8") as f:
                self.assertEqual(f.read(), "keep-me")

    def test_async_subprocess_merge_timeout_and_stdin_devnull(self) -> None:
        if is_windows():
            return

        async def _scenario() -> None:
            merged = await exec_file(
                "/bin/sh",
                ["-c", "printf 'out-line\\n'; printf 'err-line\\n' >&2"],
                timeout_ms=5000,
                merge_stderr=True,
            )
            self.assertEqual(merged.exit_code, 0)
            merged_text = merged.stdout.decode("utf-8")
            self.assertIn("out-line", merged_text)
            self.assertIn("err-line", merged_text)

            separated = await exec_file(
                "/bin/sh",
                ["-c", "printf 'only-out'; printf 'only-err' >&2"],
                timeout_ms=5000,
                merge_stderr=False,
            )
            self.assertEqual(separated.stdout, b"only-out")
            self.assertEqual(separated.stderr, b"only-err")

            timed_out = await exec_file("/bin/sh", ["-c", "sleep 5"], timeout_ms=150)
            self.assertTrue(timed_out.timed_out)

            stdin_null = await exec_file("/bin/sh", ["-c", "cat"], timeout_ms=2000)
            self.assertEqual(stdin_null.exit_code, 0)
            self.assertEqual(stdin_null.stdout, b"")

        _run_poll(_scenario())

    def test_poll_loop_dispatches_sigint_to_cancel_token(self) -> None:
        if is_windows():
            return

        async def _scenario() -> None:
            loop = asyncio.get_running_loop()
            cancel = CancelToken()
            restore = install_cancel_signals(loop, cancel)
            try:
                killer = asyncio.create_task(
                    exec_file(
                        "/bin/sh",
                        ["-c", f"sleep 0.1; kill -INT {os.getpid()}"],
                        timeout_ms=5000,
                    )
                )
                await asyncio.wait_for(cancel.wait(), timeout=3.0)
                self.assertTrue(cancel.cancelled)
                self.assertEqual(cancel.reason, "SIGINT")
                res = await killer
                self.assertEqual(res.exit_code, 0)
            finally:
                restore()

        _run_poll(_scenario())

    def test_h2_connect_pool_multiplex_half_close_and_non_200(self) -> None:
        async def _scenario() -> None:
            server = _MiniH2ConnectEchoServer()
            port = await server.start()
            pool = H2ConnectPool("127.0.0.1", port)
            cancel = CancelToken()
            try:
                a, b = await asyncio.gather(
                    pool.open_connect("docker", cancel),
                    pool.open_connect("docker", cancel),
                )
                self.assertEqual(a.status, 200)
                self.assertEqual(b.status, 200)

                await a.stream.write(b"alpha-1:")
                await b.stream.write(b"beta-1:")
                await a.stream.end(b"alpha-2")
                await b.stream.end(b"beta-2")

                res_a, res_b = await asyncio.gather(
                    _read_all_stream(a.stream, cancel),
                    _read_all_stream(b.stream, cancel),
                )
                self.assertEqual(res_a, b"alpha-1:alpha-2")
                self.assertEqual(res_b, b"beta-1:beta-2")

                for hdrs in server.seen_headers:
                    self.assertEqual(header_value(hdrs, ":method"), "CONNECT")
                    self.assertEqual(header_value(hdrs, ":authority"), "docker")
                    self.assertIsNone(header_value(hdrs, ":scheme"))
                    self.assertIsNone(header_value(hdrs, ":path"))

                denied = await pool.open_connect("deny", cancel)
                self.assertEqual(denied.status, 503)
                self.assertEqual(
                    await _read_all_stream(denied.stream, cancel),
                    b"dockerd unavailable",
                )
            finally:
                pool.close_all()
                await server.stop()

        _run_poll(_scenario())

    def test_win32_npipe_abi_structs(self) -> None:
        self.assertEqual(ctypes.sizeof(OVERLAPPED), 32)
        self.assertEqual(ctypes.sizeof(SECURITY_ATTRIBUTES), 24)
        self.assertEqual(_utf16z("AB"), b"A\x00B\x00\x00\x00")
