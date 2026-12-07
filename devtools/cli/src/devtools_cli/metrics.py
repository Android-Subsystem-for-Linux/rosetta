"""Loopback Prometheus /metrics HTTP server aggregating running/paused containers."""

from __future__ import annotations

import http.server
import json
import re
import socket
import threading
import urllib.parse
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass

from rosetta.runsc import runsc_pb2

from .adb import Device
from .io_util import UsageError, message_of, out_line, trim_space
from .net_addr import format_host_port, is_loopback_ip, split_host_port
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


@dataclass(frozen=True)
class MetricServerConfig:
    address: str
    prefix: str


MetricQueryFn = Callable[[runsc_pb2.Start, CancelToken], bytes]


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
        # Reject malformed %XX sequences explicitly.
        if re.search(r"%(?![0-9a-fA-F]{2})", raw_val):
            return ("", True)
        try:
            decoded = urllib.parse.unquote_plus(raw_val, errors="strict")
            return (decoded, False)
        except UnicodeDecodeError:
            return ("", True)
    return None


class _QuietHTTPServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


class MetricServer:
    """Loopback HTTP/1.1 server exposing /metrics with concurrency=1 scrape guard."""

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
        self._httpd: _QuietHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self._server_cancel: CancelToken | None = None
        self._scrape_lock = threading.Lock()
        self._scraping = False
        self._bound_url = ""

    @property
    def url(self) -> str:
        return self._bound_url

    def start(self, cancel: CancelToken) -> str:
        self._server_cancel = cancel
        owner = self

        class _Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                owner._handle_http(self, method="GET")

            def do_POST(self) -> None:
                owner._handle_http(self, method="POST")

            def do_PUT(self) -> None:
                owner._handle_http(self, method="PUT")

            def do_DELETE(self) -> None:
                owner._handle_http(self, method="DELETE")

            def do_HEAD(self) -> None:
                owner._handle_http(self, method="HEAD")

            def log_message(self, format: str, *args: object) -> None:
                pass

        family = socket.AF_INET6 if ":" in self._host else socket.AF_INET

        class _FamilyServer(_QuietHTTPServer):
            address_family = family

        httpd = _FamilyServer((self._host, self._requested_port), _Handler)
        bound = httpd.server_address
        self._httpd = httpd
        self._bound_url = f"http://{format_host_port(str(bound[0]), int(bound[1]))}/metrics"
        self._thread = threading.Thread(
            target=httpd.serve_forever,
            kwargs={"poll_interval": 0.1},
            name="devtools-metric-srv",
            daemon=True,
        )
        self._thread.start()
        return self._bound_url

    def close(self) -> None:
        httpd = self._httpd
        thread = self._thread
        self._httpd = None
        self._thread = None
        if httpd is not None:
            httpd.shutdown()
            httpd.server_close()
        if thread is not None and threading.current_thread() is not thread:
            thread.join(timeout=2.0)

    def run(self, cancel: CancelToken, write_url: Callable[[str], None] = out_line) -> int:
        url = self.start(cancel)
        write_url(url)
        try:
            cancel.wait()
        finally:
            self.close()
        return 0

    def _send_response(
        self,
        handler: http.server.BaseHTTPRequestHandler,
        status: int,
        content_type: str,
        body: str,
    ) -> None:
        payload = body.encode("utf-8")
        try:
            handler.send_response(status)
            handler.send_header("Content-Type", content_type)
            handler.send_header("Content-Length", str(len(payload)))
            handler.send_header("Connection", "close")
            handler.end_headers()
            if payload:
                handler.wfile.write(payload)
        except OSError:
            pass

    def _handle_http(self, handler: http.server.BaseHTTPRequestHandler, *, method: str) -> None:
        raw_url = handler.path
        q_idx = raw_url.find("?")
        pathname = raw_url if q_idx < 0 else raw_url[:q_idx]
        if pathname != "/metrics" or method != "GET":
            self._send_response(handler, 404, "text/plain; charset=utf-8", "not found\n")
            return

        filter_expr = ""
        if q_idx >= 0:
            raw_filter = _extract_query_param(raw_url[q_idx + 1 :], "runsc-sandbox-metrics-filter")
            if raw_filter is not None:
                val, is_err = raw_filter
                if is_err:
                    self._send_response(
                        handler,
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
                self._send_response(
                    handler,
                    400,
                    "text/plain; charset=utf-8",
                    "invalid runsc-sandbox-metrics-filter\n",
                )
                return

        with self._scrape_lock:
            if self._scraping:
                self._send_response(
                    handler, 503, "text/plain; charset=utf-8", "scrape already running\n"
                )
                return
            self._scraping = True

        scrape_cancel, unlink = CancelToken.link(self._server_cancel)
        timer = threading.Timer(
            _SCRAPE_TIMEOUT_SEC,
            lambda: scrape_cancel.cancel("scrape timed out"),
        )
        timer.daemon = True
        timer.start()
        try:
            text = self.scrape(filter_expr, scrape_cancel)
            self._send_response(handler, 200, _PROMETHEUS_CONTENT_TYPE, text)
        except Exception as exc:
            self._send_response(
                handler, 503, "text/plain; charset=utf-8", message_of(exc) + "\n"
            )
        finally:
            timer.cancel()
            unlink()
            with self._scrape_lock:
                self._scraping = False

    def scrape(self, filter_expr: str, cancel: CancelToken) -> str:
        list_start = runsc_pb2.Start(
            list_containers=runsc_pb2.ListContainers(format=runsc_pb2.ListContainers.JSON)
        )
        list_bytes = self._query_fn(list_start, cancel)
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
        err_lock = threading.Lock()
        first_error: list[Exception | None] = [None]

        def _scrape_one(idx: int, cid: str) -> None:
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
                raw = self._query_fn(req, local_cancel)
                snapshots[idx] = parse_prometheus_text(raw.decode("utf-8"))
            except Exception as exc:
                with err_lock:
                    if first_error[0] is None:
                        err = RuntimeError(f'容器 "{cid}": {message_of(exc)}')
                        first_error[0] = err
                        local_cancel.cancel(message_of(err))

        try:
            workers = min(_MAX_SCRAPE_CONCURRENCY, len(targets))
            with ThreadPoolExecutor(max_workers=workers) as pool:
                futures = [
                    pool.submit(_scrape_one, idx, cid) for idx, cid in enumerate(targets)
                ]
                for fut in futures:
                    fut.result()
        finally:
            unlink()

        if first_error[0] is not None:
            raise first_error[0]

        merged: MetricFamilyMap = {}
        for snap in snapshots:
            if snap is not None:
                merge_metric_families(merged, snap)
        return format_prometheus_text(merged)

    def _default_query(self, start: runsc_pb2.Start, cancel: CancelToken) -> bytes:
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
        code = session.run(cancel)
        if code != 0:
            if cancel.cancelled:
                raise RuntimeError("context canceled")
            detail = trim_space(b"".join(err_chunks).decode("utf-8", errors="replace"))
            raise RuntimeError(f"设备查询失败 (exit {code}): {detail}")
        return b"".join(out_chunks)


def start_metric_server(config: MetricServerConfig, serial: str, cancel: CancelToken) -> int:
    device = Device(serial)
    device.resolve(cancel)
    server = MetricServer(config, device.serial)
    return server.run(cancel)
