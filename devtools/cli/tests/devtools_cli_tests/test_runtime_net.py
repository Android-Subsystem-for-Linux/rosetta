"""Socket, Unix listener, subprocess, SIGINT wakeup, H2ConnectPool, and Win32 struct unit tests."""

from __future__ import annotations

import ctypes
import os
import selectors
import signal
import socket
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from types import FrameType

from devtools_cli.commands.docker import H2ConnectPool
from devtools_cli.h2_stream import H2Stream, HeaderList, header_value
from devtools_cli.h2_transport import H2Server
from devtools_cli.net_addr import listen_tcp_socket, listen_unix_socket, remove_unix_socket
from devtools_cli.npipe_win import OVERLAPPED, SECURITY_ATTRIBUTES, _utf16z
from devtools_cli.platform_util import CancelToken, is_windows
from devtools_cli.subprocess_util import exec_file


def _read_all_stream(stream: H2Stream, cancel: CancelToken) -> bytes:
    chunks: list[bytes] = []
    while True:
        chunk = stream.read(cancel)
        if not chunk:
            return b"".join(chunks)
        chunks.append(chunk)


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
        # macOS sockaddr_un.sun_path is limited to 104 bytes; Bazel TEST_TMPDIR exceeds that.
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
            finally:
                srv.close()
                remove_unix_socket(sock_path)

            regular = os.path.join(tmp, "not-a-socket")
            with open(regular, "w", encoding="utf-8") as f:
                f.write("keep-me")
            with self.assertRaises(OSError):
                listen_unix_socket(regular)
            with open(regular, "r", encoding="utf-8") as f:
                self.assertEqual(f.read(), "keep-me")

    def test_subprocess_exec_file_merge_timeout_and_stdin_devnull(self) -> None:
        if is_windows():
            return
        merged = exec_file(
            "/bin/sh",
            ["-c", "printf 'out-line\\n'; printf 'err-line\\n' >&2"],
            timeout_ms=5000,
            merge_stderr=True,
        )
        self.assertEqual(merged.exit_code, 0)
        merged_text = merged.stdout.decode("utf-8")
        self.assertIn("out-line", merged_text)
        self.assertIn("err-line", merged_text)

        separated = exec_file(
            "/bin/sh",
            ["-c", "printf 'only-out'; printf 'only-err' >&2"],
            timeout_ms=5000,
            merge_stderr=False,
        )
        self.assertEqual(separated.stdout, b"only-out")
        self.assertEqual(separated.stderr, b"only-err")

        timed_out = exec_file("/bin/sh", ["-c", "sleep 5"], timeout_ms=150)
        self.assertTrue(timed_out.timed_out)

        stdin_null = exec_file("/bin/sh", ["-c", "cat"], timeout_ms=2000)
        self.assertEqual(stdin_null.exit_code, 0)
        self.assertEqual(stdin_null.stdout, b"")

    def test_poll_selector_dispatches_sigint(self) -> None:
        if is_windows():
            return
        r_fd, w_fd = os.pipe()
        os.set_blocking(r_fd, False)
        os.set_blocking(w_fd, False)
        sel = selectors.PollSelector()
        sel.register(r_fd, selectors.EVENT_READ)
        delivered = False

        def _on_sigint(_signum: int, _frame: FrameType | None) -> None:
            nonlocal delivered
            delivered = True
            try:
                os.write(w_fd, b"x")
            except OSError:
                pass

        prev = signal.signal(signal.SIGINT, _on_sigint)
        killer_res: list[int] = []

        def _send_sig() -> None:
            res = exec_file(
                "/bin/sh",
                ["-c", f"sleep 0.1; kill -INT {os.getpid()}"],
                timeout_ms=5000,
            )
            killer_res.append(res.exit_code)

        t = threading.Thread(target=_send_sig, daemon=True)
        t.start()
        try:
            events = sel.select(timeout=3.0)
            self.assertTrue(delivered)
            self.assertGreaterEqual(len(events), 1)
            t.join(timeout=3.0)
            self.assertEqual(killer_res, [0])
        finally:
            signal.signal(signal.SIGINT, prev)
            sel.close()
            os.close(r_fd)
            os.close(w_fd)

    def test_h2_connect_pool_multiplex_half_close_and_non_200(self) -> None:
        seen_lock = threading.Lock()
        seen_headers: list[HeaderList] = []

        def _on_request(stream: H2Stream, headers: HeaderList) -> None:
            with seen_lock:
                seen_headers.append(headers)
            authority = header_value(headers, ":authority")
            if authority == "deny:80":
                stream.respond([(":status", "503")], end_stream=False)
                stream.end(b"dockerd unavailable")
                return
            stream.respond([(":status", "200")], end_stream=False)

            def _echo() -> None:
                while True:
                    try:
                        chunk = stream.read()
                    except Exception:
                        return
                    if not chunk:
                        stream.end()
                        return
                    stream.write(chunk)

            threading.Thread(target=_echo, daemon=True).start()

        server = H2Server(_on_request)
        port = server.start("127.0.0.1", 0)
        pool = H2ConnectPool("127.0.0.1", port)
        cancel = CancelToken()
        try:
            with ThreadPoolExecutor(max_workers=2) as ex:
                fa = ex.submit(pool.open_connect, "docker:80", cancel)
                fb = ex.submit(pool.open_connect, "docker:80", cancel)
                a = fa.result()
                b = fb.result()

            self.assertEqual(a.status, 200)
            self.assertEqual(b.status, 200)

            a.stream.write(b"alpha-1:")
            b.stream.write(b"beta-1:")
            a.stream.end(b"alpha-2")
            b.stream.end(b"beta-2")

            self.assertEqual(_read_all_stream(a.stream, cancel), b"alpha-1:alpha-2")
            self.assertEqual(_read_all_stream(b.stream, cancel), b"beta-1:beta-2")

            with seen_lock:
                for hdrs in seen_headers:
                    self.assertEqual(header_value(hdrs, ":method"), "CONNECT")
                    self.assertIsNone(header_value(hdrs, ":scheme"))
                    self.assertIsNone(header_value(hdrs, ":path"))

            denied = pool.open_connect("deny:80", cancel)
            self.assertEqual(denied.status, 503)
            self.assertEqual(_read_all_stream(denied.stream, cancel), b"dockerd unavailable")
        finally:
            pool.close_all()
            server.stop(graceful=False)

    def test_win32_npipe_abi_structs(self) -> None:
        self.assertEqual(ctypes.sizeof(OVERLAPPED), 32)
        self.assertEqual(ctypes.sizeof(SECURITY_ATTRIBUTES), 24)
        self.assertEqual(_utf16z("AB"), b"A\x00B\x00\x00\x00")
