"""Tests for Docker Engine stream demuxing and HTTP client endpoints."""

from __future__ import annotations

import http.server
import json
import struct
import threading
from pathlib import Path
from typing import Any, override

import pytest

from asl_device.core.docker import MAX_DOCKER_FRAME_BYTES, DockerClient, demux_docker_stream
from asl_device.core.rootfs import TarArchiveBuilder


def _frame(stream_type: int, payload: bytes) -> bytes:
    return struct.pack(">BBBBI", stream_type, 0, 0, 0, len(payload)) + payload


def test_demux_docker_stream_valid_and_stderr_callback() -> None:
    raw = (
        _frame(1, b"hello ")
        + _frame(2, b"warn 1\nKMS_ACTIVE ")
        + _frame(1, b"world\n")
        + _frame(2, b"kms_scanout_xrgb8888\ntrail")
    )
    # Split into arbitrary tiny chunks to exercise cross-chunk framing.
    chunks = [raw[i : i + 3] for i in range(0, len(raw), 3)]
    seen_stderr: list[str] = []
    stdout, stderr = demux_docker_stream(chunks, on_stderr_line=seen_stderr.append)
    assert stdout == "hello world\n"
    assert stderr == "warn 1\nKMS_ACTIVE kms_scanout_xrgb8888\ntrail"
    assert seen_stderr == ["warn 1", "KMS_ACTIVE kms_scanout_xrgb8888", "trail"]


def test_demux_docker_stream_rejects_corrupt_and_oversized_frames() -> None:
    with pytest.raises(ValueError, match="corrupt docker stream frame header"):
        demux_docker_stream([b'{"message":"No such container"}'])

    oversized = struct.pack(">BBBBI", 1, 0, 0, 0, MAX_DOCKER_FRAME_BYTES + 1)
    with pytest.raises(ValueError, match="exceeds limit"):
        demux_docker_stream([oversized])

    truncated = struct.pack(">BBBBI", 1, 0, 0, 0, 10) + b"abc"
    with pytest.raises(EOFError, match="truncated"):
        demux_docker_stream([truncated])


def test_docker_client_http_endpoints(tmp_path: Path) -> None:
    requests_seen: list[tuple[str, str]] = []

    class _Handler(http.server.BaseHTTPRequestHandler):
        @override
        def log_message(self, _fmt: str, *_args: Any) -> None:
            return

        def _send_json(self, code: int, payload: Any) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            requests_seen.append(("GET", self.path))
            if self.path == "/images/test%3Alatest/json":
                self._send_json(
                    200,
                    {
                        "Id": "sha256:test",
                        "Architecture": "amd64",
                        "Config": {"Labels": {"dev.asl.digest": "abc123"}},
                    },
                )
            elif self.path == "/images/error%3Alatest/json":
                self._send_json(500, {"message": "inspect daemon boom"})
            elif self.path == "/images/missing%3Alatest/json":
                self._send_json(404, {"message": "not found"})
            elif self.path == "/containers/cid1/json":
                self._send_json(
                    200, {"NetworkSettings": {"Networks": {"bridge": {"IPAddress": "172.17.0.2"}}}}
                )
            elif self.path == "/exec/ex1/json":
                self._send_json(200, {"ExitCode": 0})
            else:
                self._send_json(404, {})

        def do_POST(self) -> None:
            requests_seen.append(("POST", self.path))
            length = int(self.headers.get("Content-Length", "0"))
            if length > 0:
                self.rfile.read(length)
            if self.path.startswith("/images/create?"):
                if "bad%3Apull" in self.path:
                    payload = b'{"status":"Pulling"}\n{"error":"manifest unknown"}\n'
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                else:
                    self._send_json(200, {"status": "sha256:new"})
            elif self.path.startswith("/containers/create"):
                self._send_json(201, {"Id": "cid1"})
            elif self.path == "/containers/cid1/start":
                self.send_response(204)
                self.end_headers()
            elif self.path == "/containers/cid1/exec":
                self._send_json(201, {"Id": "ex1"})
            elif self.path == "/exec/ex1/start":
                body = _frame(1, b"out\n") + _frame(2, b"err\n")
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            else:
                self._send_json(404, {})

        def do_DELETE(self) -> None:
            requests_seen.append(("DELETE", self.path))
            self.send_response(204)
            self.end_headers()

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with DockerClient(f"http://127.0.0.1:{port}") as docker:
            assert docker.image_label("test:latest", "dev.asl.digest") == "abc123"
            assert docker.image_label("missing:latest", "dev.asl.digest") is None

            built: list[str] = []

            def _build_hit(b: TarArchiveBuilder) -> None:
                built.append("hit")
                b.add_bytes("a.txt", b"1")

            def _build_miss(b: TarArchiveBuilder) -> None:
                built.append("miss")
                b.add_bytes("a.txt", b"1")

            docker.ensure_image(
                repo="test",
                tag="latest",
                digest_label="dev.asl.digest",
                digest="abc123",
                log_prefix="cache-hit",
                build_tar=_build_hit,
            )
            assert built == []

            docker.ensure_image(
                repo="missing",
                tag="latest",
                digest_label="dev.asl.digest",
                digest="newdig",
                log_prefix="cache-miss",
                build_tar=_build_miss,
            )
            assert built == ["miss"]
            assert any(
                m == "POST" and p.startswith("/images/create?") and "dev.asl.digest%3Dnewdig" in p
                for m, p in requests_seen
            )

            # Non-404 inspect errors must propagate without rebuilding or importing.
            requests_seen.clear()
            with pytest.raises(RuntimeError, match=r"status=500.*inspect daemon boom"):
                docker.ensure_image(
                    repo="error",
                    tag="latest",
                    digest_label="dev.asl.digest",
                    digest="abc123",
                    log_prefix="inspect-err",
                    build_tar=_build_hit,
                )
            assert built == ["miss"]
            assert not any(
                m == "POST" and p.startswith("/images/create?") for m, p in requests_seen
            )

            # tar_path mode reuses cached image on hit and imports prebuilt file on miss.
            tar_file = tmp_path / "prebuilt.tar"
            tar_file.write_bytes(b"tar-payload")
            requests_seen.clear()
            docker.ensure_image(
                repo="test",
                tag="latest",
                digest_label="dev.asl.digest",
                digest="abc123",
                log_prefix="tar-hit",
                tar_path=str(tar_file),
            )
            assert not any(
                m == "POST" and p.startswith("/images/create?") for m, p in requests_seen
            )
            docker.ensure_image(
                repo="missing",
                tag="latest",
                digest_label="dev.asl.digest",
                digest="tardig",
                log_prefix="tar-miss",
                tar_path=str(tar_file),
            )
            assert any(
                m == "POST" and p.startswith("/images/create?") and "dev.asl.digest%3Dtardig" in p
                for m, p in requests_seen
            )

            with pytest.raises(ValueError, match="exactly one"):
                docker.ensure_image(
                    repo="test",
                    tag="latest",
                    digest_label="dev.asl.digest",
                    digest="abc123",
                    log_prefix="bad-none",
                )
            with pytest.raises(ValueError, match="exactly one"):
                docker.ensure_image(
                    repo="test",
                    tag="latest",
                    digest_label="dev.asl.digest",
                    digest="abc123",
                    log_prefix="bad-both",
                    build_tar=_build_hit,
                    tar_path=str(tar_file),
                )

            cid = docker.create_container("test:latest", ["/bin/sh"], platform="linux/amd64")
            assert cid == "cid1"
            assert any(
                m == "POST" and p == "/containers/create?platform=linux%2Famd64"
                for m, p in requests_seen
            )
            info = docker.inspect_image("test:latest")
            assert info is not None and info["Architecture"] == "amd64"
            assert docker.inspect_image("missing:latest") is None
            docker.pull_image("node:20-slim", platform="linux/amd64")
            assert any(
                m == "POST"
                and p == "/images/create?fromImage=node%3A20-slim&platform=linux%2Famd64"
                for m, p in requests_seen
            )
            with pytest.raises(RuntimeError, match="manifest unknown"):
                docker.pull_image("bad:pull", platform="linux/amd64")
            docker.start_container(cid)
            assert docker.container_ip(cid) == "172.17.0.2"
            out, err = docker.exec_container(cid, ["/bin/echo", "hi"])
            assert out == "out\n"
            assert err == "err\n"
            docker.remove_container(cid)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5.0)


def test_exec_container_stream_propagates_inspect_errors_and_null_or_nonzero_exit() -> None:
    mode = {"inspect": "null"}

    class _ExecHandler(http.server.BaseHTTPRequestHandler):
        @override
        def log_message(self, _fmt: str, *_args: Any) -> None:
            return

        def _send_json(self, code: int, payload: Any) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            if length > 0:
                self.rfile.read(length)
            if self.path == "/containers/cid1/exec":
                self._send_json(201, {"Id": "ex1"})
            elif self.path == "/exec/ex1/start":
                body = _frame(1, b"partial\n")
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            else:
                self._send_json(404, {})

        def do_GET(self) -> None:
            if self.path == "/exec/ex1/json":
                if mode["inspect"] == "null":
                    self._send_json(200, {"Running": False, "ExitCode": None})
                elif mode["inspect"] == "nonzero":
                    self._send_json(200, {"Running": False, "ExitCode": 7})
                elif mode["inspect"] == "http500":
                    self._send_json(500, {"message": "daemon inspect boom"})
                else:
                    self._send_json(200, {"Running": False, "ExitCode": 0})
            else:
                self._send_json(404, {})

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _ExecHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with DockerClient(f"http://127.0.0.1:{port}") as docker:
            mode["inspect"] = "null"
            with pytest.raises(RuntimeError, match="null ExitCode"):
                docker.exec_container_stream("cid1", ["/bin/false"])

            mode["inspect"] = "nonzero"
            with pytest.raises(RuntimeError, match="exited with code 7"):
                docker.exec_container_stream("cid1", ["/bin/false"])

            mode["inspect"] = "http500"
            with pytest.raises(Exception, match=r"500|daemon inspect boom"):
                docker.exec_container_stream("cid1", ["/bin/false"])
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5.0)
