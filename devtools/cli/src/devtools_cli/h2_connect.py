"""Asyncio + hyper-h2 HTTP/2 client pool for RFC 9113 §8.5 CONNECT multiplexing."""

from __future__ import annotations

import asyncio
from collections import deque
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any

from h2.config import H2Configuration
from h2.connection import H2Connection
from h2.errors import ErrorCodes
from h2.events import (
    ConnectionTerminated,
    DataReceived,
    Event,
    ResponseReceived,
    StreamEnded,
    StreamReset,
    WindowUpdated,
)
from h2.exceptions import H2Error
from h2.settings import SettingCodes

from .platform_util import CancelToken

HeaderTuple = tuple[str, str]
HeaderList = list[HeaderTuple]

_STREAM_WINDOW = 1024 * 1024
_CONN_WINDOW = 4 * 1024 * 1024
_RFC_INITIAL_WINDOW = 65535
_RECV_CHUNK_BYTES = 65536


def _decode_headers(raw_headers: Sequence[tuple[Any, Any]]) -> HeaderList:
    out: HeaderList = []
    for k, v in raw_headers:
        ks = k.decode("utf-8", errors="replace") if isinstance(k, bytes) else str(k)
        vs = v.decode("utf-8", errors="replace") if isinstance(v, bytes) else str(v)
        out.append((ks, vs))
    return out


def header_value(headers: Sequence[HeaderTuple], name: str) -> str | None:
    for key, value in headers:
        if key == name:
            return value
    return None


class H2StreamError(Exception):
    """Raised when an HTTP/2 CONNECT stream resets or terminates abnormally."""

    def __init__(self, message: str, code: int = 0) -> None:
        super().__init__(message)
        self.code = code


class H2ConnectStream:
    """Async stream handle backed by an _H2ClientConnection."""

    def __init__(self, conn: _H2ClientConnection, stream_id: int) -> None:
        self._conn = conn
        self.id = stream_id
        self._response_fut: asyncio.Future[HeaderList] = asyncio.get_running_loop().create_future()
        self._chunks: deque[bytes | None] = deque()
        self._data_ready = asyncio.Event()
        self._window_event = asyncio.Event()
        self._local_closed = False
        self._remote_closed = False
        self._closed = False
        self._writable_ended = False
        self._error: H2StreamError | None = None

    async def wait_response(self, cancel: CancelToken | None = None) -> HeaderList:
        if cancel is None:
            return await self._response_fut
        if cancel.cancelled:
            raise H2StreamError("cancelled")
        can_task = asyncio.create_task(cancel.wait())
        wait_set: set[asyncio.Future[Any]] = {self._response_fut, can_task}
        try:
            done, _ = await asyncio.wait(
                wait_set,
                return_when=asyncio.FIRST_COMPLETED,
            )
            if self._response_fut in done:
                return self._response_fut.result()
            raise H2StreamError("cancelled")
        finally:
            if not can_task.done():
                can_task.cancel()

    async def read(self, cancel: CancelToken | None = None) -> bytes:
        while not self._chunks:
            if self._remote_closed:
                return b""
            if self._closed:
                if self._error is not None:
                    raise self._error
                return b""
            if cancel is not None and cancel.cancelled:
                raise H2StreamError("context canceled")
            self._data_ready.clear()
            if cancel is None:
                await self._data_ready.wait()
                continue
            wait_task = asyncio.create_task(self._data_ready.wait())
            can_task = asyncio.create_task(cancel.wait())
            wait_set: set[asyncio.Task[object]] = {wait_task, can_task}
            try:
                done, _ = await asyncio.wait(wait_set, return_when=asyncio.FIRST_COMPLETED)
                if wait_task not in done:
                    raise H2StreamError("context canceled")
            finally:
                if not wait_task.done():
                    wait_task.cancel()
                if not can_task.done():
                    can_task.cancel()

        chunk = self._chunks.popleft()
        if chunk is None:
            if self._error is not None and not self._remote_closed:
                raise self._error
            return b""
        self._conn.ack_data(self.id, len(chunk))
        return chunk

    async def write(self, data: bytes) -> bool:
        if self._closed or self._writable_ended:
            return False
        if not data:
            return True
        return await self._conn.send_data(self, data, end_stream=False)

    async def end(self, data: bytes = b"") -> None:
        if self._closed or self._writable_ended:
            return
        self._writable_ended = True
        await self._conn.send_data(self, data, end_stream=True)

    def close(self, error_code: int | None = None) -> None:
        if self._closed:
            return
        self._closed = True
        self._writable_ended = True
        self._window_event.set()
        if not self._response_fut.done():
            err_code = int(ErrorCodes.CANCEL) if error_code is None else error_code
            self._response_fut.set_exception(H2StreamError("stream closed", err_code))
        unread = 0
        while self._chunks:
            item = self._chunks.popleft()
            if item is not None:
                unread += len(item)
        if unread > 0:
            self._conn.ack_data(self.id, unread)
        self._chunks.append(None)
        self._data_ready.set()
        if self._local_closed and self._remote_closed:
            self._conn.drop_stream(self.id)
            return
        if self._remote_closed and not self._local_closed and error_code is None:
            self._local_closed = True
            self._conn.end_stream_nowait(self.id)
            return
        code = int(ErrorCodes.CANCEL) if error_code is None else error_code
        self._conn.reset_stream(self.id, code)

    def _on_response(self, headers: HeaderList) -> None:
        if not self._response_fut.done():
            self._response_fut.set_result(headers)

    def _on_data(self, data: bytes) -> None:
        if data:
            self._chunks.append(data)
            self._data_ready.set()

    def _on_end_stream(self) -> None:
        self._remote_closed = True
        self._chunks.append(None)
        self._data_ready.set()

    def _on_close(self, error_code: int, message: str = "") -> None:
        if self._closed:
            return
        self._closed = True
        self._window_event.set()
        err: H2StreamError | None = None
        if error_code != 0 or message:
            err = H2StreamError(
                message or f"HTTP/2 stream reset with error code {error_code}",
                error_code,
            )
            self._error = err
        if not self._response_fut.done():
            self._response_fut.set_exception(
                err or H2StreamError("HTTP/2 stream closed before response headers")
            )
        self._chunks.append(None)
        self._data_ready.set()


class _H2ClientConnection:
    """One asyncio TCP connection running an h2.connection.H2Connection client state machine."""

    def __init__(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        on_closed: Any,
    ) -> None:
        self._reader = reader
        self._writer = writer
        self._on_closed = on_closed
        self._h2 = H2Connection(config=H2Configuration(client_side=True, header_encoding="utf-8"))
        self._streams: dict[int, H2ConnectStream] = {}
        self._closed = False

        self._h2.initiate_connection()
        self._h2.update_settings({SettingCodes.INITIAL_WINDOW_SIZE: _STREAM_WINDOW})
        if _CONN_WINDOW > _RFC_INITIAL_WINDOW:
            self._h2.increment_flow_control_window(_CONN_WINDOW - _RFC_INITIAL_WINDOW)
        self._flush_nowait()
        self._reader_task = asyncio.create_task(self._read_loop())

    @property
    def closed(self) -> bool:
        return self._closed

    def open_connect(self, authority: str) -> H2ConnectStream:
        if self._closed:
            raise H2StreamError("HTTP/2 connection closed")
        stream_id = self._h2.get_next_available_stream_id()
        stream = H2ConnectStream(self, stream_id)
        self._streams[stream_id] = stream
        # RFC 9113 §8.5: CONNECT carries only :method and :authority (no :scheme or :path).
        self._h2.send_headers(
            stream_id,
            [(":method", "CONNECT"), (":authority", authority)],
            end_stream=False,
        )
        self._flush_nowait()
        return stream

    async def send_data(self, stream: H2ConnectStream, data: bytes, *, end_stream: bool) -> bool:
        view = memoryview(data)
        offset = 0
        total = len(view)
        try:
            while offset < total:
                if self._closed or stream._closed:
                    return False
                avail = self._h2.local_flow_control_window(stream.id)
                max_frame = self._h2.max_outbound_frame_size
                if avail <= 0:
                    stream._window_event.clear()
                    await stream._window_event.wait()
                    continue
                chunk_len = min(avail, max_frame, total - offset)
                is_last = end_stream and (offset + chunk_len == total)
                self._h2.send_data(
                    stream.id,
                    bytes(view[offset : offset + chunk_len]),
                    end_stream=is_last,
                )
                if is_last:
                    stream._local_closed = True
                    self._maybe_drop_stream(stream)
                offset += chunk_len
                self._flush_nowait()
                await self._writer.drain()
            if end_stream and total == 0 and not self._closed and not stream._closed:
                self._h2.end_stream(stream.id)
                stream._local_closed = True
                self._maybe_drop_stream(stream)
                self._flush_nowait()
                await self._writer.drain()
            return True
        except (H2Error, OSError, ConnectionError):
            return False

    def _maybe_drop_stream(self, stream: H2ConnectStream) -> None:
        if stream._local_closed and stream._remote_closed:
            if self._streams.get(stream.id) is stream:
                self._streams.pop(stream.id, None)

    def drop_stream(self, stream_id: int) -> None:
        self._streams.pop(stream_id, None)

    def end_stream_nowait(self, stream_id: int) -> None:
        self._streams.pop(stream_id, None)
        if self._closed:
            return
        try:
            self._h2.end_stream(stream_id)
            self._flush_nowait()
        except H2Error:
            pass

    def ack_data(self, stream_id: int, size: int) -> None:
        if self._closed or size <= 0:
            return
        try:
            self._h2.acknowledge_received_data(size, stream_id)
            self._flush_nowait()
        except H2Error:
            pass

    def reset_stream(self, stream_id: int, error_code: int) -> None:
        self._streams.pop(stream_id, None)
        if self._closed:
            return
        try:
            self._h2.reset_stream(stream_id, error_code=error_code)
            self._flush_nowait()
        except H2Error:
            pass

    def _flush_nowait(self) -> None:
        pending = self._h2.data_to_send()
        if pending and not self._writer.is_closing():
            self._writer.write(pending)

    async def _read_loop(self) -> None:
        reason = "HTTP/2 connection closed"
        try:
            while not self._closed:
                data = await self._reader.read(_RECV_CHUNK_BYTES)
                if not data:
                    break
                events = self._h2.receive_data(data)
                for event in events:
                    self._handle_event(event)
                self._flush_nowait()
        except (H2Error, OSError, ConnectionError) as exc:
            reason = str(exc) or reason
        except asyncio.CancelledError:
            raise
        finally:
            self._shutdown(reason)

    def _handle_event(self, event: Event) -> None:
        if isinstance(event, ResponseReceived):
            stream = self._streams.get(event.stream_id)
            if stream is not None:
                stream._on_response(_decode_headers(event.headers))
        elif isinstance(event, DataReceived):
            stream = self._streams.get(event.stream_id)
            if stream is not None:
                padding = event.flow_controlled_length - len(event.data)
                if padding > 0:
                    self.ack_data(event.stream_id, padding)
                if event.data:
                    stream._on_data(event.data)
            elif event.flow_controlled_length > 0:
                self.ack_data(event.stream_id, event.flow_controlled_length)
        elif isinstance(event, StreamEnded):
            stream = self._streams.get(event.stream_id)
            if stream is not None:
                stream._on_end_stream()
                self._maybe_drop_stream(stream)
        elif isinstance(event, StreamReset):
            stream = self._streams.pop(event.stream_id, None)
            if stream is not None:
                stream._on_close(int(event.error_code))
        elif isinstance(event, WindowUpdated):
            if event.stream_id == 0:
                for st in self._streams.values():
                    st._window_event.set()
            else:
                stream = self._streams.get(event.stream_id)
                if stream is not None:
                    stream._window_event.set()
        elif isinstance(event, ConnectionTerminated):
            code = int(event.error_code) if event.error_code is not None else 0
            self._shutdown(f"HTTP/2 GOAWAY error_code={code}")

    def _shutdown(self, reason: str) -> None:
        if self._closed:
            return
        self._closed = True
        streams = list(self._streams.values())
        self._streams.clear()
        for st in streams:
            st._on_close(0, reason)
        if not self._writer.is_closing():
            try:
                self._h2.close_connection()
                self._flush_nowait()
            except H2Error:
                pass
            self._writer.close()
        self._on_closed(self)

    def close(self) -> None:
        self._shutdown("connection closed")
        if not self._reader_task.done():
            self._reader_task.cancel()


def _close_abandoned_dial(
    task: asyncio.Task[tuple[asyncio.StreamReader, asyncio.StreamWriter]],
) -> None:
    if task.cancelled():
        return
    if task.exception() is not None:
        return
    _reader, writer = task.result()
    if not writer.is_closing():
        writer.close()


@dataclass(frozen=True)
class OpenConnectResult:
    stream: H2ConnectStream
    status: int


class H2ConnectPool:
    """Multiplexes RFC 9113 §8.5 CONNECT streams on one h2c connection with stale reconnect."""

    def __init__(self, host: str, port: int) -> None:
        self._host = host
        self._port = port
        self._active: _H2ClientConnection | None = None
        self._closed = False
        self._dial_lock = asyncio.Lock()

    def _is_closed(self) -> bool:
        return self._closed

    def set_port(self, port: int) -> None:
        """Retarget future dials to a newly created adb forward port and drop any stale link."""
        self._port = port
        conn = self._active
        self._active = None
        if conn is not None:
            conn.close()

    async def open_connect(
        self,
        authority: str,
        cancel: CancelToken | None = None,
    ) -> OpenConnectResult:
        for _ in range(2):
            if self._is_closed() or (cancel is not None and cancel.cancelled):
                raise RuntimeError("cancelled")
            conn, reused = await self._acquire(cancel)
            try:
                stream = conn.open_connect(authority)
                try:
                    headers = await stream.wait_response(cancel)
                except Exception:
                    stream.close()
                    raise
                raw_status = header_value(headers, ":status") or "0"
                try:
                    status = int(raw_status, 10)
                except ValueError:
                    status = 0
                return OpenConnectResult(stream=stream, status=status)
            except Exception:
                if not reused or self._is_closed() or (cancel is not None and cancel.cancelled):
                    raise
                if self._active is conn:
                    self._active = None
                conn.close()
        raise RuntimeError("HTTP/2 CONNECT failed")

    async def _acquire(self, cancel: CancelToken | None) -> tuple[_H2ClientConnection, bool]:
        if self._active is not None and not self._active.closed:
            return self._active, True
        async with self._dial_lock:
            if self._is_closed() or (cancel is not None and cancel.cancelled):
                raise RuntimeError("cancelled")
            if self._active is not None and not self._active.closed:
                return self._active, True
            dial: asyncio.Task[tuple[asyncio.StreamReader, asyncio.StreamWriter]] = (
                asyncio.create_task(asyncio.open_connection(self._host, self._port))
            )
            can = asyncio.create_task(cancel.wait()) if cancel is not None else None
            wait_set: set[asyncio.Task[object]] = {dial}
            if can is not None:
                wait_set.add(can)
            claimed = False
            try:
                done, _ = await asyncio.wait(
                    wait_set, timeout=5.0, return_when=asyncio.FIRST_COMPLETED
                )
                if dial not in done:
                    raise RuntimeError(
                        "cancelled" if (can is not None and can in done) else "connect timed out"
                    )
                reader, writer = dial.result()
                claimed = True
            finally:
                if can is not None and not can.done():
                    can.cancel()
                if not claimed:
                    if dial.done():
                        _close_abandoned_dial(dial)
                    else:
                        dial.cancel()
                        dial.add_done_callback(_close_abandoned_dial)
            if self._is_closed() or (cancel is not None and cancel.cancelled):
                if not writer.is_closing():
                    writer.close()
                raise RuntimeError("cancelled")
            conn = _H2ClientConnection(reader, writer, self._on_conn_closed)
            self._active = conn
            return conn, False

    def _on_conn_closed(self, conn: _H2ClientConnection) -> None:
        if self._active is conn:
            self._active = None

    def close_all(self) -> None:
        self._closed = True
        conn = self._active
        self._active = None
        if conn is not None:
            conn.close()
