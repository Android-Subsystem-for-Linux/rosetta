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
from typing import Any
from unittest import mock

from devtools_cli.commands.docker import _start_local_listener
from devtools_cli.net_addr import listen_tcp_socket, listen_unix_socket, remove_unix_socket
from devtools_cli.npipe_win import (
    OVERLAPPED,
    SECURITY_ATTRIBUTES,
    STATUS_PENDING,
    STATUS_SUCCESS,
    NamedPipeConn,
    NamedPipeServer,
    _utf16z,
)
from devtools_common.h2_connect import H2ConnectPool, H2ConnectStream, header_value
from devtools_common.platform import (
    CancelToken,
    install_cancel_signals,
    is_windows,
    run_poll,
)
from devtools_common.subprocess_util import exec_file

from .test_h2_docker import _ProgrammableH2Server


async def _read_all_stream(stream: H2ConnectStream, cancel: CancelToken) -> bytes:
    chunks: list[bytes] = []
    while True:
        chunk = await stream.read(cancel)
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
            with open(regular, encoding="utf-8") as f:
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

        run_poll(_scenario())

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

        run_poll(_scenario())

    def test_h2_connect_pool_multiplex_half_close_and_non_200(self) -> None:
        async def _scenario() -> None:
            server = _ProgrammableH2Server()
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
                    b"denied",
                )
            finally:
                pool.close_all()
                await server.stop()

        run_poll(_scenario())

    def test_win32_npipe_abi_structs(self) -> None:
        self.assertEqual(ctypes.sizeof(OVERLAPPED), 32)
        self.assertEqual(ctypes.sizeof(SECURITY_ATTRIBUTES), 24)
        self.assertEqual(_utf16z("AB"), b"A\x00B\x00\x00\x00")

    def test_win32_npipe_close_waits_for_inflight_io(self) -> None:
        class _FakeWin32Api:
            def __init__(self) -> None:
                self._lock = threading.Lock()
                self._next_handle = 0x100
                self.open_handles: set[int] = set()
                self.disconnected: list[int] = []
                self.uaf_errors: list[str] = []
                self.double_close_errors: list[str] = []
                self.events: dict[int, threading.Event] = {}
                self.in_wait = threading.Event()
                self.release_after_cancel = threading.Event()

            def _alloc_handle(self, *, is_event: bool = False) -> int:
                with self._lock:
                    h = self._next_handle
                    self._next_handle += 4
                    self.open_handles.add(h)
                    if is_event:
                        self.events[h] = threading.Event()
                    return h

            def _require_open(self, op: str, h: int) -> None:
                with self._lock:
                    if h not in self.open_handles:
                        self.uaf_errors.append(f"{op} on closed handle {h:#x}")

            def _ptr_val(self, ptr: Any) -> int:
                return int(ptr.value or 0) if isinstance(ptr, ctypes.c_void_p) else int(ptr)

            def create_event(self, _sa: Any, _manual: int, _init: int, _name: Any) -> int:
                return self._alloc_handle(is_event=True)

            def set_event(self, ptr: Any) -> int:
                h = self._ptr_val(ptr)
                self._require_open("SetEvent", h)
                ev = self.events.get(h)
                if ev is not None:
                    ev.set()
                return 1

            def close_handle(self, ptr: Any) -> int:
                h = self._ptr_val(ptr)
                with self._lock:
                    if h not in self.open_handles:
                        self.double_close_errors.append(f"CloseHandle on closed handle {h:#x}")
                        return 0
                    self.open_handles.remove(h)
                return 1

            def convert_sddl(self, _sddl: Any, _rev: int, out_sd: Any, _out_len: Any) -> int:
                out_sd._obj.value = 0xDEAD
                return 1

            def local_free(self, _ptr: Any) -> None:
                return None

            def create_named_pipe(self, *_args: Any) -> int:
                return self._alloc_handle()

            def connect_named_pipe(self, ptr: Any, ov_ptr: Any) -> int:
                h = self._ptr_val(ptr)
                self._require_open("ConnectNamedPipe", h)
                ov_ptr._obj.Internal = STATUS_PENDING
                return 0

            def disconnect_named_pipe(self, ptr: Any) -> int:
                h = self._ptr_val(ptr)
                self._require_open("DisconnectNamedPipe", h)
                self.disconnected.append(h)
                return 1

            def read_file(self, ptr: Any, _buf: Any, _cap: int, _got: Any, ov_ptr: Any) -> int:
                h = self._ptr_val(ptr)
                self._require_open("ReadFile", h)
                ov_ptr._obj.Internal = STATUS_PENDING
                return 0

            def cancel_io_ex(self, ptr: Any, _ov: Any) -> int:
                h = self._ptr_val(ptr)
                self._require_open("CancelIoEx", h)
                return 1

            def wait_multiple(self, count: int, handles: Any, _all: int, _timeout: int) -> int:
                h_list = [int(handles[i] or 0) for i in range(count)]
                for h in h_list:
                    self._require_open("WaitForMultipleObjects", h)
                self.in_wait.set()
                self.events[h_list[1]].wait(timeout=3.0)
                self.release_after_cancel.wait(timeout=3.0)
                for h in h_list:
                    self._require_open("WaitForMultipleObjects(after)", h)
                return 1

            def get_overlapped_result(
                self, ptr: Any, _ov: Any, _transferred: Any, _wait: int
            ) -> int:
                h = self._ptr_val(ptr)
                self._require_open("GetOverlappedResult", h)
                return 0

        # 1. NamedPipeConn: close() during blocked read() defers Disconnect/CloseHandle until exit.
        conn_api = _FakeWin32Api()
        pipe_h = conn_api._alloc_handle()
        conn = NamedPipeConn(conn_api, pipe_h)  # type: ignore[arg-type]
        cancel_h = conn._cancel_event
        read_out: list[bytes] = []

        t_read = threading.Thread(target=lambda: read_out.append(conn.read()))
        t_read.start()
        self.assertTrue(conn_api.in_wait.wait(timeout=3.0))

        conn.close()
        self.assertIn(pipe_h, conn_api.open_handles)
        self.assertIn(cancel_h, conn_api.open_handles)

        conn_api.release_after_cancel.set()
        t_read.join(timeout=3.0)
        self.assertFalse(t_read.is_alive())
        self.assertEqual(read_out, [b""])
        self.assertEqual(conn_api.uaf_errors, [])
        self.assertEqual(conn_api.double_close_errors, [])
        self.assertEqual(conn_api.disconnected, [pipe_h])
        self.assertEqual(conn_api.open_handles, set())

        # 2. NamedPipeServer: close() during blocked accept() keeps stop_event alive until exit.
        srv_api = _FakeWin32Api()
        with mock.patch("devtools_cli.npipe_win._api", return_value=srv_api):
            srv = NamedPipeServer(r"\\.\pipe\test-pipe")
        stop_h = srv._stop_event
        accept_out: list[NamedPipeConn | None] = []

        t_acc = threading.Thread(target=lambda: accept_out.append(srv.accept()))
        t_acc.start()
        self.assertTrue(srv_api.in_wait.wait(timeout=3.0))

        srv.close()
        self.assertIn(stop_h, srv_api.open_handles)

        srv_api.release_after_cancel.set()
        t_acc.join(timeout=3.0)
        self.assertFalse(t_acc.is_alive())
        self.assertEqual(accept_out, [None])
        self.assertEqual(srv_api.uaf_errors, [])
        self.assertEqual(srv_api.double_close_errors, [])
        self.assertEqual(srv_api.open_handles, set())

    def test_win32_npipe_read_fast_async_completion_and_unset_error(self) -> None:
        class _FastCompleteApi:
            def __init__(self, mode: str) -> None:
                self._mode = mode
                self.closed_events: list[int] = []

            def create_event(self, _sa: Any, _manual: int, _init: int, _name: Any) -> int:
                return 0x200

            def close_handle(self, ptr: Any) -> int:
                h = int(ptr.value or 0) if isinstance(ptr, ctypes.c_void_p) else int(ptr)
                self.closed_events.append(h)
                return 1

            def set_event(self, _ptr: Any) -> int:
                return 1

            def cancel_io_ex(self, _ptr: Any, _ov: Any) -> int:
                return 1

            def disconnect_named_pipe(self, _ptr: Any) -> int:
                return 1

            def read_file(self, _ptr: Any, buf: Any, _cap: int, _got: Any, ov_ptr: Any) -> int:
                if self._mode == "fast_data":
                    ctypes.memmove(buf, b"hello", 5)
                    ov_ptr._obj.Internal = STATUS_SUCCESS
                    ov_ptr._obj.InternalHigh = 5
                    return 0
                if self._mode == "fast_zero":
                    ov_ptr._obj.Internal = STATUS_SUCCESS
                    ov_ptr._obj.InternalHigh = 0
                    return 0
                # Immediate failure that leaves ov.Internal untouched (_UNSET_STATUS).
                return 0

        fast_conn = NamedPipeConn(_FastCompleteApi("fast_data"), 0x100)  # type: ignore[arg-type]
        self.assertEqual(fast_conn.read(64), b"hello")
        fast_conn.close()

        zero_conn = NamedPipeConn(_FastCompleteApi("fast_zero"), 0x100)  # type: ignore[arg-type]
        self.assertEqual(zero_conn.read(64), b"")
        zero_conn.close()

        err_conn = NamedPipeConn(_FastCompleteApi("immediate_fail"), 0x100)  # type: ignore[arg-type]
        with self.assertRaisesRegex(OSError, "0xffffffff"):
            err_conn.read(64)
        err_conn.close()

    def test_win32_docker_listener_close_closes_raced_accepted_conn(self) -> None:
        closed_conns: list[str] = []
        dispatched: list[object] = []

        class _FakeConn:
            def __init__(self, tag: str) -> None:
                self._tag = tag

            def close(self) -> None:
                closed_conns.append(self._tag)

        class _FakePipeServer:
            def __init__(self, _address: str) -> None:
                self.entered = threading.Event()
                self.release = threading.Event()

            def accept(self) -> _FakeConn:
                self.entered.set()
                self.release.wait(timeout=3.0)
                return _FakeConn("late-accepted")

            def close(self) -> None:
                self.release.set()

        async def _scenario() -> None:
            cancel = CancelToken()
            fake_holder: list[_FakePipeServer] = []

            def _make_server(addr: str) -> _FakePipeServer:
                srv = _FakePipeServer(addr)
                fake_holder.append(srv)
                return srv

            with (
                mock.patch("devtools_cli.commands.docker.is_windows", return_value=True),
                mock.patch(
                    "devtools_cli.commands.docker.NamedPipeServer", side_effect=_make_server
                ),
            ):
                endpoint, close_fn = await _start_local_listener(
                    r"\\.\pipe\test-docker",
                    dispatched.append,
                    cancel,
                )
                self.assertEqual(endpoint, "npipe://///./pipe/test-docker")
                # Wait until accept() is blocked inside the worker thread.
                while not fake_holder or not fake_holder[0].entered.is_set():
                    await asyncio.sleep(0.01)
                await close_fn()

        run_poll(_scenario())
        self.assertEqual(dispatched, [])
        self.assertEqual(closed_conns, ["late-accepted"])
