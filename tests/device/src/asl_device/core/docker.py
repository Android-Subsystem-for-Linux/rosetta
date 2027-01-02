"""In-process Docker Engine HTTP client backed by devtools_common LoopbackDockerBridge and httpx."""

from __future__ import annotations

import contextlib
import json
import os
import ssl
import struct
import sys
import tempfile
import time
import urllib.parse
from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence
from types import TracebackType
from typing import Any

import httpx

from devtools_common.docker_tunnel import DockerTlsBundle, LoopbackDockerBridge

from .context import APP_TARGET
from .rootfs import TarArchiveBuilder, write_tar_file

MAX_DOCKER_FRAME_BYTES = 16 * 1024 * 1024


def demux_docker_stream(
    chunks: Iterable[bytes],
    on_stderr_line: Callable[[str], None] | None = None,
) -> tuple[str, str]:
    """Decode Docker's 8-byte multiplexed stdout/stderr frames from an iterable of byte chunks."""
    stdout_buf, stderr_buf, buf = bytearray(), bytearray(), bytearray()
    stderr_pending = ""
    chunk_iter, eof = iter(chunks), False

    def _fill(needed: int) -> bool:
        nonlocal eof
        while len(buf) < needed and not eof:
            nxt = next(chunk_iter, None)
            if nxt is None:
                eof = True
                break
            if nxt:
                buf.extend(nxt)
        return len(buf) >= needed

    while _fill(8):
        stream_type, r1, r2, r3, size = struct.unpack_from(">BBBBI", buf, 0)
        del buf[:8]
        if stream_type not in (1, 2) or (r1 | r2 | r3) != 0:
            bad = bytes([stream_type, r1, r2, r3]) + struct.pack(">I", size)
            raise ValueError(f"corrupt docker stream frame header: {bad.hex()}")
        if size > MAX_DOCKER_FRAME_BYTES:
            raise ValueError(
                f"docker stream frame size {size} exceeds limit {MAX_DOCKER_FRAME_BYTES}"
            )
        if not _fill(size):
            raise EOFError(f"truncated docker stream frame: need {size} bytes, got {len(buf)}")
        payload = bytes(buf[:size])
        del buf[:size]
        if stream_type == 1:
            stdout_buf.extend(payload)
            continue
        stderr_buf.extend(payload)
        if on_stderr_line is not None:
            stderr_pending += payload.decode("utf-8", errors="replace")
            if "\n" in stderr_pending:
                head, stderr_pending = stderr_pending.rsplit("\n", 1)
                for line in head.split("\n"):
                    on_stderr_line(line)

    if on_stderr_line is not None and stderr_pending:
        on_stderr_line(stderr_pending)
    return (
        stdout_buf.decode("utf-8", errors="replace"),
        stderr_buf.decode("utf-8", errors="replace"),
    )


def _iter_file_chunks(path: str, chunk_size: int = 256 * 1024) -> Iterator[bytes]:
    with open(path, "rb") as fh:
        while chunk := fh.read(chunk_size):
            yield chunk


def _build_ssl_context(bundle: DockerTlsBundle) -> ssl.SSLContext:
    ctx = ssl.create_default_context(cadata=bundle.cert_pem)
    with tempfile.TemporaryDirectory(prefix="rosetta-docker-tls-") as tmp_dir:
        cert_path = os.path.join(tmp_dir, "cert.pem")
        key_path = os.path.join(tmp_dir, "key.pem")
        with open(cert_path, "w", encoding="utf-8") as cf:
            cf.write(bundle.cert_pem)
        with open(key_path, "w", encoding="utf-8") as kf:
            kf.write(bundle.key_pem)
        ctx.load_cert_chain(certfile=cert_path, keyfile=key_path)
    return ctx


class DockerClient:
    """Synchronous Docker Engine API client speaking over an in-process H2ConnectPool bridge."""

    def __init__(
        self,
        base_url: str,
        bridge: LoopbackDockerBridge | None = None,
        *,
        ssl_context: ssl.SSLContext | None = None,
    ) -> None:
        self._bridge = bridge
        # Disable HTTP/1.1 keep-alive pooling on the loopback hop so hijacked/streamed
        # endpoints never poison subsequent requests; device transport stays multiplexed over H2.
        self._client = httpx.Client(
            base_url=base_url,
            verify=ssl_context if ssl_context is not None else True,
            limits=httpx.Limits(max_keepalive_connections=0),
        )

    @classmethod
    def connect(cls, serial: str, *, adb_bin: str = "adb") -> DockerClient:
        bridge = LoopbackDockerBridge(serial, adb_bin, target=APP_TARGET)
        port = bridge.start()
        try:
            ssl_ctx = _build_ssl_context(bridge.tls_bundle)
        except Exception:
            bridge.stop()
            raise
        docker = cls(f"https://127.0.0.1:{port}", bridge, ssl_context=ssl_ctx)
        deadline = time.monotonic() + 20.0
        last_err = ""
        while time.monotonic() < deadline:
            try:
                resp = docker._client.get("/_ping", timeout=5.0)
                if resp.status_code == 200:
                    return docker
                last_err = f"status={resp.status_code}"
            except Exception as exc:
                last_err = str(exc)
            time.sleep(0.2)
        docker.close()
        raise RuntimeError(f"in-process docker bridge did not become ready: {last_err}")

    def __enter__(self) -> DockerClient:
        return self

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        _exc: BaseException | None,
        _tb: TracebackType | None,
    ) -> None:
        self.close()

    def close(self) -> None:
        self._client.close()
        if self._bridge is not None:
            self._bridge.stop()
            self._bridge = None

    def _request_json(
        self,
        op: str,
        method: str,
        path: str,
        *,
        body: Any = None,
        timeout: float = 30.0,
        ok_codes: Sequence[int] = (200,),
        parse_json: bool = True,
    ) -> Any:
        resp = self._client.request(method, path, json=body, timeout=timeout)
        if resp.status_code not in ok_codes:
            raise RuntimeError(f"{op} status={resp.status_code} body={resp.text}")
        if not parse_json:
            return None
        try:
            return resp.json()
        except ValueError as exc:
            raise RuntimeError(f"{op} bad response: {resp.text}") from exc

    def _stream_demux(
        self,
        op: str,
        method: str,
        path: str,
        *,
        body: Any = None,
        timeout: float = 120.0,
        on_stderr_line: Callable[[str], None] | None = None,
    ) -> tuple[str, str]:
        with self._client.stream(method, path, json=body, timeout=timeout) as resp:
            if resp.status_code != 200:
                msg = resp.read()[:4096].decode("utf-8", errors="replace")
                raise RuntimeError(f"{op} status={resp.status_code} body={msg}")
            return demux_docker_stream(resp.iter_bytes(), on_stderr_line)

    def inspect_image(self, ref: str) -> dict[str, Any] | None:
        resp = self._client.get(f"/images/{urllib.parse.quote(ref, safe='')}/json", timeout=15.0)
        if resp.status_code == 404:
            return None
        if resp.status_code != 200:
            raise RuntimeError(f"inspect image {ref} status={resp.status_code} body={resp.text}")
        data = resp.json()
        if not isinstance(data, dict):
            raise RuntimeError(f"inspect image {ref} returned non-object JSON")
        return data

    def image_exists(self, ref: str) -> bool:
        return self.inspect_image(ref) is not None

    def image_label(self, ref: str, key: str) -> str | None:
        info = self.inspect_image(ref)
        if info is None:
            return None
        labels = info.get("Config", {}).get("Labels") or {}
        val = labels.get(key)
        return str(val) if val is not None else None

    def pull_image(self, ref: str, *, platform: str = "", timeout: float = 600.0) -> None:
        params: list[tuple[str, str]] = [("fromImage", ref)]
        if platform:
            params.append(("platform", platform))
        with self._client.stream(
            "POST",
            f"/images/create?{urllib.parse.urlencode(params)}",
            timeout=timeout,
        ) as resp:
            if resp.status_code != 200:
                msg = resp.read()[:4096].decode("utf-8", errors="replace")
                raise RuntimeError(f"pull image {ref} status={resp.status_code} body={msg}")
            for line in resp.iter_lines():
                stripped = line.strip()
                if not stripped:
                    continue
                try:
                    event = json.loads(stripped)
                except ValueError:
                    continue
                if isinstance(event, dict) and (event.get("error") or event.get("errorDetail")):
                    detail = event.get("error") or event.get("errorDetail")
                    raise RuntimeError(f"pull image {ref} failed: {detail}")

    def import_image_file(
        self,
        repo: str,
        tag: str,
        tar_path: str,
        *,
        labels: Mapping[str, str] | None = None,
        timeout: float = 600.0,
    ) -> None:
        params: list[tuple[str, str]] = [("fromSrc", "-"), ("repo", repo), ("tag", tag)]
        if labels:
            params.extend(("changes", f"LABEL {k}={labels[k]}") for k in sorted(labels))
        size = os.path.getsize(tar_path)
        resp = self._client.post(
            f"/images/create?{urllib.parse.urlencode(params)}",
            content=_iter_file_chunks(tar_path),
            headers={"Content-Type": "application/x-tar", "Content-Length": str(size)},
            timeout=timeout,
        )
        if resp.status_code != 200 or '"error"' in resp.text:
            raise RuntimeError(f"docker image import status={resp.status_code} body={resp.text}")

    def ensure_image(
        self,
        *,
        repo: str,
        tag: str,
        digest_label: str,
        digest: str,
        log_prefix: str,
        build_tar: Callable[[TarArchiveBuilder], None] | None = None,
        tar_path: str | None = None,
        timeout: float = 600.0,
    ) -> None:
        if (build_tar is None) == (tar_path is None):
            raise ValueError("ensure_image requires exactly one of build_tar or tar_path")
        ref = f"{repo}:{tag}"
        if self.image_label(ref, digest_label) == digest:
            print(f"{log_prefix}: reusing cached image {ref} (digest={digest})", file=sys.stderr)
            return
        print(
            f"{log_prefix}: importing container image {ref} (digest={digest})...",
            file=sys.stderr,
        )
        if tar_path is not None:
            self.import_image_file(
                repo, tag, tar_path, labels={digest_label: digest}, timeout=timeout
            )
            return
        assert build_tar is not None
        fd, tmp_path = tempfile.mkstemp(prefix=f"rosetta-{log_prefix}-", suffix=".tar")
        os.close(fd)
        try:
            write_tar_file(tmp_path, 0, 0, build_tar)
            self.import_image_file(
                repo, tag, tmp_path, labels={digest_label: digest}, timeout=timeout
            )
        finally:
            if os.path.exists(tmp_path):
                os.remove(tmp_path)

    def put_archive(self, cid: str, dst_dir: str, tar_bytes: bytes) -> None:
        resp = self._client.put(
            f"/containers/{cid}/archive?path={dst_dir}",
            content=tar_bytes,
            headers={"Content-Type": "application/x-tar", "Content-Length": str(len(tar_bytes))},
            timeout=30.0,
        )
        if resp.status_code != 200:
            raise RuntimeError(f"put archive status={resp.status_code} body={resp.text}")

    def create_container(
        self,
        image: str,
        cmd: Sequence[str],
        labels: Mapping[str, str] | None = None,
        env: Sequence[str] | None = None,
        *,
        platform: str = "",
    ) -> str:
        return self.create_container_with_config(
            {
                "Image": image,
                "Cmd": list(cmd),
                "Env": list(env) if env else None,
                "Labels": dict(labels) if labels else None,
                "Tty": False,
            },
            platform=platform,
        )

    def create_container_with_config(
        self,
        body: Mapping[str, Any],
        *,
        platform: str = "",
    ) -> str:
        path = "/containers/create"
        if platform:
            path += f"?{urllib.parse.urlencode([('platform', platform)])}"
        res: dict[str, Any] = self._request_json(
            "create container", "POST", path, body=dict(body), ok_codes=(201,)
        )
        cid = str(res.get("Id", ""))
        if not cid:
            raise RuntimeError("create container returned empty Id")
        return cid

    def container_ip(self, cid: str) -> str:
        inspected: dict[str, Any] = self._request_json(
            "inspect container", "GET", f"/containers/{cid}/json", timeout=15.0
        )
        networks: dict[str, Any] = inspected.get("NetworkSettings", {}).get("Networks", {}) or {}
        for name in sorted(networks):
            ip = str(networks[name].get("IPAddress", "")).strip()
            if ip:
                return ip
        raise RuntimeError(f"container {cid} has no IP address assigned")

    def start_container(self, cid: str) -> None:
        self._request_json(
            "start container",
            "POST",
            f"/containers/{cid}/start",
            ok_codes=(204, 304),
            parse_json=False,
        )

    def stop_container(self, cid: str, *, timeout_sec: int = 10) -> None:
        self._request_json(
            "stop container",
            "POST",
            f"/containers/{cid}/stop?t={timeout_sec}",
            timeout=float(timeout_sec) + 20.0,
            ok_codes=(204, 304),
            parse_json=False,
        )

    def remove_container(self, cid: str) -> None:
        with contextlib.suppress(Exception):
            self._client.delete(f"/containers/{cid}?force=1", timeout=15.0)

    def wait_container(self, cid: str, *, timeout: float = 180.0) -> int:
        waited: dict[str, Any] = self._request_json(
            "wait container", "POST", f"/containers/{cid}/wait", timeout=timeout
        )
        return int(waited.get("StatusCode", -1))

    def container_logs(self, cid: str, *, timeout: float = 30.0) -> tuple[str, str]:
        return self._stream_demux(
            "container logs", "GET", f"/containers/{cid}/logs?stdout=1&stderr=1", timeout=timeout
        )

    def run_container(
        self,
        image: str,
        cmd: Sequence[str],
        labels: Mapping[str, str] | None = None,
        env: Sequence[str] | None = None,
        timeout: float = 180.0,
    ) -> tuple[str, str, int]:
        cid = self.create_container(image, cmd, labels, env)
        try:
            self.start_container(cid)
            code = self.wait_container(cid, timeout=timeout)
            stdout, stderr = self.container_logs(cid, timeout=30.0)
            return stdout, stderr, code
        finally:
            self.remove_container(cid)

    def _create_exec(self, cid: str, cmd: Sequence[str], *, attach: bool) -> str:
        created: dict[str, Any] = self._request_json(
            "exec create",
            "POST",
            f"/containers/{cid}/exec",
            body={"AttachStdout": attach, "AttachStderr": attach, "Tty": False, "Cmd": list(cmd)},
            timeout=15.0,
            ok_codes=(201,),
        )
        exec_id = str(created.get("Id", ""))
        if not exec_id:
            raise RuntimeError("exec create returned empty Id")
        return exec_id

    def exec_container_detached(self, cid: str, cmd: Sequence[str]) -> None:
        exec_id = self._create_exec(cid, cmd, attach=False)
        self._request_json(
            "exec start detached",
            "POST",
            f"/exec/{exec_id}/start",
            body={"Detach": True, "Tty": False},
            timeout=15.0,
            parse_json=False,
        )

    def exec_container_stream(
        self,
        cid: str,
        cmd: Sequence[str],
        *,
        timeout: float = 120.0,
        on_stderr_line: Callable[[str], None] | None = None,
    ) -> tuple[str, str]:
        exec_id = self._create_exec(cid, cmd, attach=True)
        stdout, stderr = self._stream_demux(
            "exec start",
            "POST",
            f"/exec/{exec_id}/start",
            body={"Detach": False, "Tty": False},
            timeout=timeout,
            on_stderr_line=on_stderr_line,
        )
        inspect_deadline = time.monotonic() + 5.0
        while True:
            st: dict[str, Any] = self._request_json(
                "exec inspect", "GET", f"/exec/{exec_id}/json", timeout=15.0
            )
            raw_exit = st.get("ExitCode")
            if raw_exit is not None:
                if isinstance(raw_exit, bool) or not isinstance(raw_exit, int):
                    raise RuntimeError(f"exec inspect returned invalid ExitCode: {raw_exit!r}")
                if raw_exit != 0:
                    raise RuntimeError(f"exec exited with code {raw_exit}")
                return stdout, stderr
            if not st.get("Running") or time.monotonic() >= inspect_deadline:
                raise RuntimeError(f"exec inspect returned null ExitCode (state={st})")
            time.sleep(0.05)

    def exec_container(
        self, cid: str, cmd: Sequence[str], *, timeout: float = 120.0
    ) -> tuple[str, str]:
        return self.exec_container_stream(cid, cmd, timeout=timeout)
