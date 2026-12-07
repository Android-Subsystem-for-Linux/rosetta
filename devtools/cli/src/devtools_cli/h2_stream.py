"""Thread-safe HTTP/2 stream handle, header helpers, and non-blocking wake pipe."""

from __future__ import annotations

import os
import threading
from collections import deque
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

from h2.errors import ErrorCodes

from .platform_util import CancelToken

if TYPE_CHECKING:
    from .h2_transport import H2ConnectionLoop

HeaderTuple = tuple[str, str]
HeaderList = list[HeaderTuple]


def header_value(headers: Sequence[HeaderTuple], name: str) -> str | None:
    for key, value in headers:
        if key == name:
            return value
    return None


def header_values(headers: Sequence[HeaderTuple], name: str) -> list[str]:
    return [value for key, value in headers if key == name]


class H2StreamError(Exception):
    """Raised when an HTTP/2 stream resets or terminates abnormally."""

    def __init__(self, message: str, code: int = 0) -> None:
        super().__init__(message)
        self.code = code


class H2Stream:
    """Thread-safe stream handle backed by an H2ConnectionLoop."""

    def __init__(self, loop: H2ConnectionLoop, stream_id: int) -> None:
        self._loop = loop
        self.id = stream_id
        self._cond = threading.Condition()
        self._response_headers: HeaderList | None = None
        self._trailers: HeaderList = []
        self._chunks: deque[bytes] = deque()
        self._recv_eof = False
        self._closed = False
        self._rst_code = 0
        self._error = ""
        self._writable_ended = False
        self._on_close_cbs: list[Callable[[int], None]] = []

    def add_close_callback(self, cb: Callable[[int], None]) -> None:
        fire_code: int | None = None
        with self._cond:
            if self._closed:
                fire_code = self._rst_code
            else:
                self._on_close_cbs.append(cb)
        if fire_code is not None:
            try:
                cb(fire_code)
            except Exception:
                pass

    @property
    def closed(self) -> bool:
        with self._cond:
            return self._closed

    def wait_response(self, cancel: CancelToken | None = None) -> HeaderList:
        unreg = (
            cancel.add_callback(self._notify_all) if cancel is not None else (lambda: None)
        )
        try:
            with self._cond:
                while (
                    self._response_headers is None
                    and not self._closed
                    and (cancel is None or not cancel.cancelled)
                ):
                    self._cond.wait()
                if cancel is not None and cancel.cancelled:
                    raise H2StreamError("cancelled")
                if self._response_headers is not None:
                    return list(self._response_headers)
                if self._rst_code != 0:
                    raise H2StreamError(
                        f"HTTP/2 stream reset with error code {self._rst_code}",
                        self._rst_code,
                    )
                raise H2StreamError(self._error or "HTTP/2 stream closed before response headers")
        finally:
            unreg()

    def read(self, cancel: CancelToken | None = None) -> bytes:
        """Read next data chunk; returns b'' on clean EOF, raises H2StreamError on abnormal close."""
        unreg = (
            cancel.add_callback(self._notify_all) if cancel is not None else (lambda: None)
        )
        try:
            with self._cond:
                while (
                    not self._chunks
                    and not self._recv_eof
                    and not self._closed
                    and (cancel is None or not cancel.cancelled)
                ):
                    self._cond.wait()
                if self._chunks:
                    return self._chunks.popleft()
                if cancel is not None and cancel.cancelled:
                    raise H2StreamError("context canceled")
                if self._error != "" and not self._recv_eof:
                    raise H2StreamError(self._error, self._rst_code)
                if self._rst_code != 0 and not self._recv_eof:
                    raise H2StreamError(f"stream reset: {self._rst_code}", self._rst_code)
                return b""
        finally:
            unreg()

    def wait_trailers(self, cancel: CancelToken | None = None) -> tuple[HeaderList, HeaderList]:
        unreg = (
            cancel.add_callback(self._notify_all) if cancel is not None else (lambda: None)
        )
        try:
            with self._cond:
                while (
                    not self._recv_eof
                    and not self._closed
                    and (cancel is None or not cancel.cancelled)
                ):
                    self._cond.wait()
                return (
                    list(self._response_headers or []),
                    list(self._trailers),
                )
        finally:
            unreg()

    def respond(self, headers: Sequence[HeaderTuple], *, end_stream: bool = False) -> None:
        with self._cond:
            if self._closed or self._writable_ended:
                return
            if end_stream:
                self._writable_ended = True
        self._loop._enqueue_respond(self.id, list(headers), end_stream)

    def write(self, data: bytes) -> bool:
        with self._cond:
            if self._closed or self._writable_ended:
                return False
        if not data:
            return True
        return self._loop._enqueue_data(self.id, data, end_stream=False)

    def end(self, data: bytes = b"") -> None:
        with self._cond:
            if self._closed or self._writable_ended:
                return
            self._writable_ended = True
        self._loop._enqueue_data(self.id, data, end_stream=True)

    def send_trailers(self, trailers: Sequence[HeaderTuple]) -> None:
        with self._cond:
            if self._closed or self._writable_ended:
                return
            self._writable_ended = True
        self._loop._enqueue_trailers(self.id, list(trailers))

    def close(self, error_code: int = int(ErrorCodes.CANCEL)) -> None:
        with self._cond:
            if self._closed:
                return
            self._closed = True
            self._writable_ended = True
            self._cond.notify_all()
        self._loop._enqueue_reset(self.id, error_code)

    def _notify_all(self) -> None:
        with self._cond:
            self._cond.notify_all()

    def _on_response(self, headers: HeaderList) -> None:
        with self._cond:
            self._response_headers = headers
            self._cond.notify_all()

    def _on_data(self, data: bytes) -> None:
        if not data:
            return
        with self._cond:
            self._chunks.append(data)
            self._cond.notify_all()

    def _on_trailers(self, trailers: HeaderList) -> None:
        with self._cond:
            self._trailers = trailers
            self._cond.notify_all()

    def _on_end_stream(self) -> None:
        with self._cond:
            self._recv_eof = True
            self._cond.notify_all()

    def _on_close(self, error_code: int, error: str = "") -> None:
        cbs: list[Callable[[int], None]]
        with self._cond:
            if self._closed:
                return
            self._closed = True
            if error_code != 0 and self._rst_code == 0:
                self._rst_code = error_code
            if error and not self._error:
                self._error = error
            cbs = list(self._on_close_cbs)
            self._on_close_cbs.clear()
            self._cond.notify_all()
        for cb in cbs:
            try:
                cb(error_code)
            except Exception:
                pass


@dataclass
class _StreamState:
    stream_id: int
    handle: H2Stream
    send_buf: bytearray = field(default_factory=bytearray)
    send_eof: bool = False
    pending_trailers: HeaderList | None = None
    local_ended: bool = False
    recv_eof: bool = False
    closed: bool = False


def _decode_headers(raw_headers: Sequence[tuple[Any, Any]]) -> HeaderList:
    out: HeaderList = []
    for k, v in raw_headers:
        ks = k.decode("utf-8", errors="replace") if isinstance(k, bytes) else str(k)
        vs = v.decode("utf-8", errors="replace") if isinstance(v, bytes) else str(v)
        out.append((ks, vs))
    return out


class _WakePipe:
    """Non-blocking self-pipe for waking selectors.PollSelector across threads/signals."""

    def __init__(self) -> None:
        r_fd, w_fd = os.pipe()
        os.set_blocking(r_fd, False)
        os.set_blocking(w_fd, False)
        self._lock = threading.Lock()
        self.read_fd = r_fd
        self.write_fd = w_fd

    def wake(self) -> None:
        with self._lock:
            if self.write_fd < 0:
                return
            try:
                os.write(self.write_fd, b"\x01")
            except OSError:
                pass

    def drain(self) -> None:
        with self._lock:
            if self.read_fd < 0:
                return
            while True:
                try:
                    data = os.read(self.read_fd, 256)
                    if not data:
                        break
                except OSError:
                    break

    def close(self) -> None:
        with self._lock:
            for attr in ("write_fd", "read_fd"):
                fd = getattr(self, attr)
                if fd >= 0:
                    setattr(self, attr, -1)
                    try:
                        os.close(fd)
                    except OSError:
                        pass
