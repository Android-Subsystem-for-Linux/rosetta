"""Asyncio loopback Prometheus /metrics HTTP server aggregating running/paused containers."""

from __future__ import annotations

import asyncio
import json
import re
import urllib.parse
from collections.abc import Awaitable, Callable
from dataclasses import dataclass

from rosetta.runsc import runsc_pb2

from .adb import Device
from .io_util import UsageError, message_of, out_line, trim_space
from .net_addr import format_host_port, is_loopback_ip, listen_tcp_socket, split_host_port
from .platform_util import CancelToken
from .prometheus import (
    MetricFamilyMap,
    format_prometheus_text,
    is_valid_exporter_prefix,
    merge_metric_families,
    parse_prometheus_text,
)
from .session import EdgeSession, EdgeSessionOptions

_PROMETHEUS_CONTENT_TYPE = "text/plain; version=0.0.4; charset=utf-8"
_SCRAPE_TIMEOUT_SEC = 30.0
_MAX_SCRAPE_CONCURRENCY = 4
_DIGITS_RE = re.compile(r"^\d+$")
_HTTP_REASON = {
    200: "OK",
    400: "Bad Request",
    404: "Not Found",
    503: "Service Unavailable",
}


@dataclass(frozen=True)
class MetricServerConfig:
    address: str
    prefix: str


MetricQueryFn = Callable[[runsc_pb2.Start, CancelToken], Awaitable[bytes]]


def validate_metric_server_config(config: MetricServerConfig) -> tuple[str, int]:
    """Validate --listen loopback IP + port and --exporter-prefix."""
    split = split_host_port(config.address)
    if split is None or not is_loopback_ip(split[0]):
        raise UsageError(
            f'runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 "{config.address}"'
        )
    host, port_text = split
    if not _DIGITS_RE.match(port_text):
        raise UsageError(f'runsc metric-server: 无效的监听端口 "{port_text}"')
    port = int(port_text, 10)
    if port < 0 or port > 65535:
        raise UsageError(f'runsc metric-server: 无效的监听端口 "{port_text}"')
    if not is_valid_exporter_prefix(config.prefix):
        raise UsageError(f'runsc metric-server: 无效的指标前缀 "{config.prefix}"')
    return host, port


def _extract_query_param(query: str, name: str) -> tuple[str, bool] | None:
    for pair in query.split("&"):
        if not pair:
            continue
        eq = pair.find("=")
        raw_key = pair if eq < 0 else pair[:eq]
        if raw_key != name:
            continue
        if eq < 0:
            return ("", False)
        raw_val = pair[eq + 1 :]
        if re.search(r"%(?![0-9a-fA-F]{2})", raw_val):
            return ("", True)
        try:
            decoded = urllib.parse.unquote_plus(raw_val, errors="strict")
            return (decoded, False)
        except UnicodeDecodeError:
            return ("", True)
    return None


class MetricServer:
    """Asyncio HTTP/1.1 server exposing /metrics with single-flight scrape guard."""

    def __init__(
        self,
        config: MetricServerConfig,
        serial: str,
        query_fn: MetricQueryFn | None = None,
    ) -> None:
        self._config = config
        self._serial = serial
        self._host, self._requested_port = validate_metric_server_config(config)
        self._query_fn: MetricQueryFn = (
            query_fn if query_fn is not None else self._default_query
        )
        self._server: asyncio.Server | None = None
        self._server_cancel: CancelToken | None = None
        self._scraping = False
        self._bound_url = ""

    @property
    def url(self) -> str:
        return self._bound_url

    async def start(self, cancel: CancelToken) -> str:
        self._server_cancel = cancel
        sock, bound_host, bound_port = listen_tcp_socket(
            self._host, self._requested_port, backlog=64
        )
        try:
            server = await asyncio.start_server(self._handle_client, sock=sock)
        except Exception:
            try:
                sock.close()
            except OSError:
                pass
            raise
        self._server = server
        self._bound_url = f"http://{format_host_port(bound_host, bound_port)}/metrics"
        return self._bound_url

    async def close(self) -> None:
        server = self._server
        self._server = None
        if server is None:
            return
        server.close()
        try:
            await asyncio.wait_for(server.wait_closed(), timeout=0.5)
        except TimeoutError:
            close_clients = getattr(server, "close_clients", None)
            if callable(close_clients):
                close_clients()
            try:
                await asyncio.wait_for(server.wait_closed(), timeout=0.25)
            except TimeoutError:
                pass

    async def run(self, cancel: CancelToken, write_url: Callable[[str], None] = out_line) -> int:
        url = await self.start(cancel)
        write_url(url)
        try:
            await cancel.wait()
        finally:
            await self.close()
        return 0

    async def _send_response(
        self,
        writer: asyncio.StreamWriter,
        status: int,
        content_type: str,
        body: str,
    ) -> None:
        payload = body.encode("utf-8")
        reason = _HTTP_REASON.get(status, "Error")
        header = (
            f"HTTP/1.1 {status} {reason}\r\n"
            f"Content-Type: {content_type}\r\n"
            f"Content-Length: {len(payload)}\r\n"
            f"Connection: close\r\n"
            f"\r\n"
        ).encode("ascii")
        try:
            writer.write(header)
            if payload:
                writer.write(payload)
            await writer.drain()
        except OSError:
            pass

    async def _handle_client(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
    ) -> None:
        try:
            try:
                raw_req_line = await asyncio.wait_for(reader.readline(), timeout=10.0)
            except TimeoutError:
                return
            if not raw_req_line:
                return
            # Consume remaining HTTP/1.1 request headers up to blank line.
            while True:
                line = await asyncio.wait_for(reader.readline(), timeout=10.0)
                if not line or line in (b"\r\n", b"\n"):
                    break
            parts = raw_req_line.decode("latin1").strip().split(" ")
            if len(parts) < 2:
                await self._send_response(writer, 400, "text/plain; charset=utf-8", "bad request\n")
                return
            method, raw_url = parts[0], parts[1]
            await self._dispatch_http(writer, method, raw_url)
        except Exception:
            pass
        finally:
            try:
                writer.close()
                await writer.wait_closed()
            except OSError:
                pass

    async def _dispatch_http(
        self,
        writer: asyncio.StreamWriter,
        method: str,
        raw_url: str,
    ) -> None:
        q_idx = raw_url.find("?")
        pathname = raw_url if q_idx < 0 else raw_url[:q_idx]
        if pathname != "/metrics" or method != "GET":
            await self._send_response(writer, 404, "text/plain; charset=utf-8", "not found\n")
            return

        filter_expr = ""
        if q_idx >= 0:
            raw_filter = _extract_query_param(raw_url[q_idx + 1 :], "runsc-sandbox-metrics-filter")
            if raw_filter is not None:
                val, is_err = raw_filter
                if is_err:
                    await self._send_response(
                        writer,
                        400,
                        "text/plain; charset=utf-8",
                        "invalid runsc-sandbox-metrics-filter\n",
                    )
                    return
                filter_expr = val

        if filter_expr:
            try:
                re.compile(filter_expr)
            except re.error:
                await self._send_response(
                    writer,
                    400,
                    "text/plain; charset=utf-8",
                    "invalid runsc-sandbox-metrics-filter\n",
                )
                return

        if self._scraping:
            await self._send_response(
                writer, 503, "text/plain; charset=utf-8", "scrape already running\n"
            )
            return
        self._scraping = True

        scrape_cancel, unlink = CancelToken.link(self._server_cancel)
        loop = asyncio.get_running_loop()
        timer = loop.call_later(
            _SCRAPE_TIMEOUT_SEC,
            lambda: scrape_cancel.cancel("scrape timed out"),
        )
        try:
            text = await self.scrape(filter_expr, scrape_cancel)
            await self._send_response(writer, 200, _PROMETHEUS_CONTENT_TYPE, text)
        except Exception as exc:
            await self._send_response(
                writer, 503, "text/plain; charset=utf-8", message_of(exc) + "\n"
            )
        finally:
            timer.cancel()
            unlink()
            self._scraping = False

    async def scrape(self, filter_expr: str, cancel: CancelToken) -> str:
        list_start = runsc_pb2.Start(
            list_containers=runsc_pb2.ListContainers(format=runsc_pb2.ListContainers.JSON)
        )
        list_bytes = await self._query_fn(list_start, cancel)
        try:
            parsed: object = json.loads(list_bytes.decode("utf-8"))
        except Exception as exc:
            raise RuntimeError(f"runsc list: {message_of(exc)}") from exc
        if not isinstance(parsed, list):
            raise RuntimeError("runsc list: expected JSON array")

        targets: list[str] = []
        for item in parsed:
            if not isinstance(item, dict):
                continue
            status = str(item.get("status", ""))
            cid = str(item.get("id", ""))
            if cid and status in ("running", "paused"):
                targets.append(cid)

        if not targets:
            return ""

        snapshots: list[MetricFamilyMap | None] = [None] * len(targets)
        local_cancel, unlink = CancelToken.link(cancel)
        sem = asyncio.Semaphore(_MAX_SCRAPE_CONCURRENCY)
        first_error: list[Exception | None] = [None]

        async def _scrape_one(idx: int, cid: str) -> None:
            async with sem:
                if local_cancel.cancelled:
                    return
                req = runsc_pb2.Start(
                    export_metrics=runsc_pb2.ExportMetrics(
                        container_id=cid,
                        prefix=self._config.prefix,
                        filter=filter_expr,
                    )
                )
                try:
                    raw = await self._query_fn(req, local_cancel)
                    snapshots[idx] = parse_prometheus_text(raw.decode("utf-8"), sandbox=cid)
                except Exception as exc:
                    if first_error[0] is None:
                        err = RuntimeError(f'容器 "{cid}": {message_of(exc)}')
                        first_error[0] = err
                        local_cancel.cancel(message_of(err))

        try:
            await asyncio.gather(*(_scrape_one(idx, cid) for idx, cid in enumerate(targets)))
        finally:
            unlink()

        if first_error[0] is not None:
            raise first_error[0]

        merged: MetricFamilyMap = {}
        for snap in snapshots:
            if snap is not None:
                merge_metric_families(merged, snap)
        return format_prometheus_text(merged)

    async def _default_query(self, start: runsc_pb2.Start, cancel: CancelToken) -> bytes:
        out_chunks: list[bytes] = []
        err_chunks: list[bytes] = []
        session = EdgeSession(
            EdgeSessionOptions(
                start=start,
                serial=self._serial,
                input_source=None,
                write_stdout=out_chunks.append,
                write_stderr=err_chunks.append,
            )
        )
        code = await session.run(cancel)
        if code != 0:
            if cancel.cancelled:
                raise RuntimeError("context canceled")
            detail = trim_space(b"".join(err_chunks).decode("utf-8", errors="replace"))
            raise RuntimeError(f"设备查询失败 (exit {code}): {detail}")
        return b"".join(out_chunks)


async def start_metric_server(
    config: MetricServerConfig,
    serial: str,
    cancel: CancelToken,
) -> int:
    device = Device(serial)
    await device.resolve(cancel)
    server = MetricServer(config, device.serial)
    return await server.run(cancel)
