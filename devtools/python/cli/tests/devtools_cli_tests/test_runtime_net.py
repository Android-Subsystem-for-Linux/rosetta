"""Asyncio PollSelector, loopback TCP listener, subprocess, SIGINT, and Docker mTLS tests."""

from __future__ import annotations

import asyncio
import os
import shutil
import socket
import threading
import unittest
from unittest import mock

from devtools_cli.commands.docker import (
    _configure_docker_context,
    _mk_cert_dir,
    _start_local_listener,
    _write_bundle,
    to_host_path,
)
from devtools_cli.net_addr import listen_tcp_socket
from devtools_common.docker_tunnel import DockerTlsBundle, fetch_tls_bundle
from devtools_common.h2_connect import H2ConnectPool, H2ConnectStream, header_value
from devtools_common.platform import CancelToken, install_cancel_signals, is_windows, run_poll
from devtools_common.subprocess_util import ExecResult, exec_file

from .test_h2_docker import _ProgrammableH2Server


async def _read_all_stream(stream: H2ConnectStream, cancel: CancelToken) -> bytes:
    chunks: list[bytes] = []
    while chunk := await stream.read(cancel):
        chunks.append(chunk)
    return b"".join(chunks)


class RuntimeNetTest(unittest.TestCase):
    def test_tcp_loopback_slice(self) -> None:
        srv, _, port = listen_tcp_socket("127.0.0.1", 0)
        srv.setblocking(True)
        received: list[bytes] = []

        def _accept() -> None:
            conn, _ = srv.accept()
            with conn:
                buf = bytearray()
                while chunk := conn.recv(4096):
                    buf.extend(chunk)
                received.append(bytes(buf))

        t = threading.Thread(target=_accept, daemon=True)
        t.start()
        try:
            view = memoryview(b"PREFIX__HELLO_SUBARRAY__SUFFIX")[8:22]
            with socket.create_connection(("127.0.0.1", port), timeout=3.0) as client:
                client.sendall(view)
                client.shutdown(socket.SHUT_WR)
            t.join(timeout=3.0)
            self.assertEqual(received, [b"HELLO_SUBARRAY"])
        finally:
            srv.close()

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
            self.assertIn("out-line", merged.stdout.decode("utf-8"))
            self.assertIn("err-line", merged.stdout.decode("utf-8"))

            separated = await exec_file(
                "/bin/sh",
                ["-c", "printf 'only-out'; printf 'only-err' >&2"],
                timeout_ms=5000,
            )
            self.assertEqual(separated.stdout, b"only-out")
            self.assertEqual(separated.stderr, b"only-err")

            self.assertTrue(
                (await exec_file("/bin/sh", ["-c", "sleep 5"], timeout_ms=150)).timed_out
            )
            stdin_null = await exec_file("/bin/sh", ["-c", "cat"], timeout_ms=2000)
            self.assertEqual((stdin_null.exit_code, stdin_null.stdout), (0, b""))

        run_poll(_scenario())

    def test_poll_loop_dispatches_sigint_to_cancel_token(self) -> None:
        if is_windows():
            return

        async def _scenario() -> None:
            cancel = CancelToken()
            restore = install_cancel_signals(asyncio.get_running_loop(), cancel)
            try:
                killer = asyncio.create_task(
                    exec_file(
                        "/bin/sh", ["-c", f"sleep 0.1; kill -INT {os.getpid()}"], timeout_ms=5000
                    )
                )
                await asyncio.wait_for(cancel.wait(), timeout=3.0)
                self.assertEqual((cancel.cancelled, cancel.reason), (True, "SIGINT"))
                self.assertEqual((await killer).exit_code, 0)
            finally:
                restore()

        run_poll(_scenario())

    def test_h2_connect_pool_multiplex_half_close_and_tls_bundle(self) -> None:
        async def _scenario() -> None:
            server = _ProgrammableH2Server()
            port = await server.start()
            pool = H2ConnectPool("127.0.0.1", port)
            cancel = CancelToken()
            try:
                bundle = await fetch_tls_bundle(pool, cancel)
                self.assertEqual(bundle, DockerTlsBundle(cert_pem="CERT-PEM", key_pem="KEY-PEM"))

                a, b = await asyncio.gather(
                    pool.open_connect("docker", cancel),
                    pool.open_connect("docker", cancel),
                )
                await a.stream.write(b"alpha-1:")
                await b.stream.write(b"beta-1:")
                await a.stream.end(b"alpha-2")
                await b.stream.end(b"beta-2")
                res_a, res_b = await asyncio.gather(
                    _read_all_stream(a.stream, cancel), _read_all_stream(b.stream, cancel)
                )
                self.assertEqual((res_a, res_b), (b"alpha-1:alpha-2", b"beta-1:beta-2"))

                for hdrs in server.seen_headers:
                    self.assertEqual(header_value(hdrs, ":method"), "CONNECT")
                    self.assertIsNone(header_value(hdrs, ":scheme"))
                    self.assertIsNone(header_value(hdrs, ":path"))

                denied = await pool.open_connect("deny", cancel)
                self.assertEqual(denied.status, 503)
                self.assertEqual(await _read_all_stream(denied.stream, cancel), b"denied")
            finally:
                pool.close_all()
                await server.stop()

        run_poll(_scenario())

    def test_docker_tcp_listener_mtls_context_and_windows_path(self) -> None:
        with mock.patch("devtools_cli.commands.docker.is_windows", return_value=True):
            self.assertEqual(to_host_path("/c/Users/a/cert.pem"), "C:/Users/a/cert.pem")

        async def _scenario() -> None:
            endpoint, close_fn = await _start_local_listener("127.0.0.1", 0, lambda _: None)
            cert_dir = _mk_cert_dir()
            seen: list[list[str]] = []

            async def _fake_exec(_file: str, args: list[str], **_kw: object) -> ExecResult:
                seen.append(list(args))
                code = 1 if args[:2] == ["context", "inspect"] else 0
                return ExecResult(code, b"", b"", False, False, "")

            try:
                host_dir, cert_p, key_p = _write_bundle(cert_dir, DockerTlsBundle("CERT", "KEY"))
                if not is_windows():
                    self.assertEqual(os.stat(host_dir).st_mode & 0o777, 0o700)
                    self.assertEqual(os.stat(key_p).st_mode & 0o777, 0o600)
                with (
                    mock.patch(
                        "devtools_cli.commands.docker.shutil.which", return_value="/bin/docker"
                    ),
                    mock.patch("devtools_cli.commands.docker.exec_file", side_effect=_fake_exec),
                ):
                    ok = await _configure_docker_context(
                        "asl", "DEV1", endpoint, cert_p, key_p, CancelToken()
                    )
                self.assertTrue(ok)
                self.assertEqual(seen[1][:3], ["context", "create", "asl"])
                self.assertEqual(
                    seen[1][-1], f"host={endpoint},ca={cert_p},cert={cert_p},key={key_p}"
                )
            finally:
                shutil.rmtree(cert_dir, ignore_errors=True)
                await close_fn()

        run_poll(_scenario())
