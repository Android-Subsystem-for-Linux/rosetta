"""Non-blocking selectors.PollSelector + hyper-h2 HTTP/2 client & server transport."""

from __future__ import annotations

import errno
import selectors
import socket
import threading
import time
from collections import deque
from collections.abc import Callable, Sequence

from h2.config import H2Configuration
from h2.connection import H2Connection
from h2.errors import ErrorCodes
from h2.events import (
    ConnectionTerminated,
    DataReceived,
    Event,
    RequestReceived,
    ResponseReceived,
    StreamEnded,
    StreamReset,
    TrailersReceived,
    WindowUpdated,
)
from h2.exceptions import H2Error
from h2.settings import SettingCodes

from .h2_stream import (
    H2Stream,
    H2StreamError,
    HeaderList,
    HeaderTuple,
    _decode_headers,
    _StreamState,
    _WakePipe,
)
from .net_addr import listen_tcp_socket

_DEFAULT_MAX_CONCURRENT_STREAMS = 128
_DEFAULT_STREAM_WINDOW = 1024 * 1024
_DEFAULT_CONN_WINDOW = 4 * 1024 * 1024
_RFC_INITIAL_WINDOW = 65535
_RECV_CHUNK_BYTES = 65536


OnRequestCallback = Callable[[H2Stream, HeaderList], None]


class H2ConnectionLoop:
    """Owns one socket + H2Connection driven by selectors.PollSelector on a dedicated thread."""

    def __init__(
        self,
        sock: socket.socket,
        *,
        is_server: bool,
        on_request: OnRequestCallback | None = None,
        on_closed: Callable[[H2ConnectionLoop], None] | None = None,
    ) -> None:
        sock.setblocking(False)
        try:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        except OSError:
            pass
        self._sock = sock
        self._is_server = is_server
        self._on_request = on_request
        self._on_closed = on_closed

        cfg = H2Configuration(client_side=not is_server, header_encoding="utf-8")
        self._conn = H2Connection(config=cfg)
        self._wake = _WakePipe()
        self._cmd_lock = threading.Lock()
        self._cmds: deque[Callable[[], None]] = deque()
        self._streams: dict[int, _StreamState] = {}
        self._tx_buf = bytearray()
        self._closed = False
        self._closing = False
        self._graceful_deadline = 0.0
        self._done_event = threading.Event()

        self._conn.initiate_connection()
        if is_server:
            self._conn.update_settings(
                {
                    SettingCodes.MAX_CONCURRENT_STREAMS: _DEFAULT_MAX_CONCURRENT_STREAMS,
                    SettingCodes.INITIAL_WINDOW_SIZE: _DEFAULT_STREAM_WINDOW,
                }
            )
        else:
            self._conn.update_settings(
                {
                    SettingCodes.ENABLE_PUSH: 0,
                    SettingCodes.INITIAL_WINDOW_SIZE: _DEFAULT_STREAM_WINDOW,
                }
            )
        self._conn.increment_flow_control_window(_DEFAULT_CONN_WINDOW - _RFC_INITIAL_WINDOW)
        self._collect_outbound()

        self._thread = threading.Thread(target=self._run, name="devtools-h2-io", daemon=True)
        self._thread.start()

    @property
    def closed(self) -> bool:
        return self._done_event.is_set()

    def request(self, headers: Sequence[HeaderTuple], *, end_stream: bool = False) -> H2Stream:
        if self._done_event.is_set():
            raise H2StreamError("HTTP/2 session is closed")
        ready = threading.Event()
        result: list[H2Stream | None] = [None]
        err_box: list[Exception | None] = [None]

        def _cmd() -> None:
            try:
                if self._closed or self._closing:
                    raise H2StreamError("HTTP/2 session is closed")
                sid = self._conn.get_next_available_stream_id()
                self._conn.send_headers(sid, list(headers), end_stream=end_stream)
                handle = H2Stream(self, sid)
                st = _StreamState(stream_id=sid, handle=handle, local_ended=end_stream)
                self._streams[sid] = st
                result[0] = handle
                self._collect_outbound()
            except Exception as exc:
                err_box[0] = exc
            finally:
                ready.set()

        if not self._post(_cmd):
            raise H2StreamError("HTTP/2 session is closed")
        ready.wait()
        if err_box[0] is not None:
            raise err_box[0]
        assert result[0] is not None
        return result[0]

    def close(self, *, graceful: bool = False, timeout: float = 5.0) -> None:
        if self._done_event.is_set():
            return

        def _cmd() -> None:
            if not graceful:
                self._closed = True
                return
            if not self._closing:
                self._closing = True
                self._graceful_deadline = time.monotonic() + timeout
                try:
                    self._conn.close_connection(error_code=ErrorCodes.NO_ERROR)
                except H2Error:
                    self._closed = True
                self._collect_outbound()
                self._check_graceful_done()

        self._post(_cmd)
        self._done_event.wait(timeout=timeout + 1.0 if graceful else 2.0)
        if not self._done_event.is_set():
            self._post(self._force_close)
            self._done_event.wait(timeout=1.0)
        if threading.current_thread() is not self._thread:
            self._thread.join(timeout=1.0)

    def _force_close(self) -> None:
        self._closed = True

    def _post(self, fn: Callable[[], None]) -> bool:
        with self._cmd_lock:
            if self._done_event.is_set():
                return False
            self._cmds.append(fn)
        self._wake.wake()
        return True

    def _enqueue_respond(self, stream_id: int, headers: HeaderList, end_stream: bool) -> None:
        def _cmd() -> None:
            st = self._streams.get(stream_id)
            if st is None or st.closed or st.local_ended:
                return
            try:
                self._conn.send_headers(stream_id, headers, end_stream=end_stream)
                if end_stream:
                    st.local_ended = True
                    self._maybe_rfc81_reset(st)
                    self._prune_if_done(st)
            except H2Error:
                st.closed = True
                self._streams.pop(stream_id, None)
            self._collect_outbound()
            self._check_graceful_done()

        self._post(_cmd)

    def _enqueue_data(self, stream_id: int, data: bytes, *, end_stream: bool) -> bool:
        def _cmd() -> None:
            st = self._streams.get(stream_id)
            if st is None or st.closed or st.local_ended:
                return
            if data:
                st.send_buf.extend(data)
            if end_stream:
                st.send_eof = True
            self._drain_stream(st)
            self._collect_outbound()
            self._check_graceful_done()

        return self._post(_cmd)

    def _enqueue_trailers(self, stream_id: int, trailers: HeaderList) -> None:
        def _cmd() -> None:
            st = self._streams.get(stream_id)
            if st is None or st.closed or st.local_ended:
                return
            st.pending_trailers = trailers
            self._drain_stream(st)
            self._collect_outbound()
            self._check_graceful_done()

        self._post(_cmd)

    def _enqueue_reset(self, stream_id: int, error_code: int) -> None:
        def _cmd() -> None:
            st = self._streams.pop(stream_id, None)
            if st is not None:
                st.closed = True
            try:
                self._conn.reset_stream(stream_id, error_code=error_code)
            except H2Error:
                pass
            self._collect_outbound()
            self._check_graceful_done()

        self._post(_cmd)

    def _maybe_rfc81_reset(self, st: _StreamState) -> None:
        # RFC 9113 §8.1: if server ends response before receiving client END_STREAM, send RST_STREAM(NO_ERROR).
        if self._is_server and not st.recv_eof:
            try:
                self._conn.reset_stream(st.stream_id, error_code=ErrorCodes.NO_ERROR)
            except H2Error:
                pass
            st.closed = True

    def _prune_if_done(self, st: _StreamState) -> None:
        if st.closed or (st.local_ended and st.recv_eof):
            self._streams.pop(st.stream_id, None)
            if not st.closed:
                st.closed = True
                st.handle._on_close(0)

    def _drain_stream(self, st: _StreamState) -> None:
        if st.closed or st.local_ended:
            return
        sid = st.stream_id
        try:
            while st.send_buf:
                win = self._conn.local_flow_control_window(sid)
                if win <= 0:
                    return
                max_frame = self._conn.max_outbound_frame_size
                n = min(len(st.send_buf), win, max_frame)
                chunk = bytes(st.send_buf[:n])
                del st.send_buf[:n]
                finish_now = (not st.send_buf) and st.send_eof and (st.pending_trailers is None)
                self._conn.send_data(sid, chunk, end_stream=finish_now)
                if finish_now:
                    st.local_ended = True
                    self._prune_if_done(st)
                    return

            if st.pending_trailers is not None:
                trailers = st.pending_trailers
                st.pending_trailers = None
                self._conn.send_headers(sid, trailers, end_stream=True)
                st.local_ended = True
                self._maybe_rfc81_reset(st)
                self._prune_if_done(st)
            elif st.send_eof:
                self._conn.end_stream(sid)
                st.local_ended = True
                self._prune_if_done(st)
        except H2Error:
            st.closed = True
            self._streams.pop(sid, None)
            st.handle._on_close(int(ErrorCodes.INTERNAL_ERROR), "HTTP/2 send error")

    def _collect_outbound(self) -> None:
        data = self._conn.data_to_send()
        if data:
            self._tx_buf.extend(data)

    def _check_graceful_done(self) -> None:
        if not self._closing or self._closed:
            return
        if not self._streams and not self._tx_buf:
            self._closed = True

    def _drain_commands(self) -> None:
        while True:
            with self._cmd_lock:
                if not self._cmds:
                    return
                fn = self._cmds.popleft()
            fn()

    def _handle_events(self, events: Sequence[Event]) -> None:
        for ev in events:
            st: _StreamState | None
            if isinstance(ev, RequestReceived):
                headers = _decode_headers(ev.headers)
                handle = H2Stream(self, ev.stream_id)
                new_st = _StreamState(stream_id=ev.stream_id, handle=handle)
                self._streams[ev.stream_id] = new_st
                if self._on_request is not None:
                    self._on_request(handle, headers)
            elif isinstance(ev, ResponseReceived):
                st = self._streams.get(ev.stream_id)
                if st is not None:
                    st.handle._on_response(_decode_headers(ev.headers))
            elif isinstance(ev, DataReceived):
                st = self._streams.get(ev.stream_id)
                if st is not None:
                    st.handle._on_data(bytes(ev.data))
                if ev.flow_controlled_length > 0:
                    try:
                        self._conn.acknowledge_received_data(
                            ev.flow_controlled_length, ev.stream_id
                        )
                    except H2Error:
                        pass
            elif isinstance(ev, TrailersReceived):
                st = self._streams.get(ev.stream_id)
                if st is not None:
                    st.handle._on_trailers(_decode_headers(ev.headers))
            elif isinstance(ev, StreamEnded):
                st = self._streams.get(ev.stream_id)
                if st is not None:
                    st.recv_eof = True
                    st.handle._on_end_stream()
                    self._prune_if_done(st)
            elif isinstance(ev, StreamReset):
                st = self._streams.pop(ev.stream_id, None)
                if st is not None:
                    st.closed = True
                    st.handle._on_close(int(ev.error_code))
            elif isinstance(ev, WindowUpdated):
                if ev.stream_id == 0:
                    for active in list(self._streams.values()):
                        self._drain_stream(active)
                else:
                    st = self._streams.get(ev.stream_id)
                    if st is not None:
                        self._drain_stream(st)
            elif isinstance(ev, ConnectionTerminated):
                self._closed = True

    def _flush_tx_socket(self) -> None:
        while self._tx_buf:
            try:
                sent = self._sock.send(self._tx_buf)
            except BlockingIOError:
                return
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    return
                self._closed = True
                return
            if sent <= 0:
                self._closed = True
                return
            del self._tx_buf[:sent]

    def _is_closed(self) -> bool:
        return self._closed

    def _run(self) -> None:
        sel = selectors.PollSelector()
        sock_events = selectors.EVENT_READ
        try:
            sel.register(self._wake.read_fd, selectors.EVENT_READ, "wake")
            sel.register(self._sock, sock_events, "sock")

            while not self._is_closed():
                self._drain_commands()
                self._collect_outbound()
                self._flush_tx_socket()
                self._check_graceful_done()
                if self._is_closed():
                    break

                want_events = selectors.EVENT_READ | (
                    selectors.EVENT_WRITE if self._tx_buf else 0
                )
                if want_events != sock_events:
                    sel.modify(self._sock, want_events, "sock")
                    sock_events = want_events

                timeout: float | None = None
                if self._closing:
                    rem = self._graceful_deadline - time.monotonic()
                    if rem <= 0:
                        self._closed = True
                        break
                    timeout = rem

                try:
                    ready = sel.select(timeout=timeout)
                except InterruptedError:
                    continue

                for key, mask in ready:
                    if key.data == "wake":
                        self._wake.drain()
                    elif key.data == "sock":
                        if mask & selectors.EVENT_WRITE:
                            self._flush_tx_socket()
                        if mask & selectors.EVENT_READ and not self._closed:
                            self._read_socket()
        finally:
            try:
                sel.close()
            except Exception:
                pass
            try:
                self._sock.shutdown(socket.SHUT_WR if self._closing else socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                self._sock.close()
            except OSError:
                pass

            # Drain any commands posted concurrently with shutdown so callers do not deadlock.
            self._done_event.set()
            with self._cmd_lock:
                remaining_cmds = list(self._cmds)
                self._cmds.clear()
            for fn in remaining_cmds:
                fn()

            for st in list(self._streams.values()):
                st.closed = True
                st.handle._on_close(0, "EOF")
            self._streams.clear()
            self._wake.close()
            if self._on_closed is not None:
                self._on_closed(self)

    def _read_socket(self) -> None:
        while not self._closed:
            try:
                chunk = self._sock.recv(_RECV_CHUNK_BYTES)
            except BlockingIOError:
                return
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    return
                self._closed = True
                return
            if not chunk:
                self._closed = True
                return
            try:
                events = self._conn.receive_data(chunk)
            except H2Error:
                self._closed = True
                return
            self._handle_events(events)
            self._collect_outbound()
            self._flush_tx_socket()
            self._check_graceful_done()


class H2Server:
    """Loopback h2c server accepting TCP connections via selectors.PollSelector."""

    def __init__(self, on_request: OnRequestCallback) -> None:
        self._on_request = on_request
        self._lock = threading.Lock()
        self._sock: socket.socket | None = None
        self._bound_port = 0
        self._wake: _WakePipe | None = None
        self._stopped = False
        self._sessions: set[H2ConnectionLoop] = set()
        self._thread: threading.Thread | None = None

    @property
    def port(self) -> int:
        return self._bound_port

    def start(self, host: str = "127.0.0.1", port: int = 0, backlog: int = 64) -> int:
        sock, _, bound_port = listen_tcp_socket(host, port, backlog=backlog)
        self._sock = sock
        self._bound_port = bound_port
        self._wake = _WakePipe()
        self._stopped = False
        self._thread = threading.Thread(target=self._accept_loop, name="devtools-h2-srv", daemon=True)
        self._thread.start()
        return bound_port

    def stop(self, *, graceful: bool = False) -> None:
        with self._lock:
            if self._stopped:
                return
            self._stopped = True
            wake = self._wake
            sessions = list(self._sessions)
            thread = self._thread
        if wake is not None:
            wake.wake()
        if thread is not None and threading.current_thread() is not thread:
            thread.join(timeout=2.0)
        for sess in sessions:
            sess.close(graceful=graceful)
        with self._lock:
            self._sessions.clear()

    def _on_session_closed(self, sess: H2ConnectionLoop) -> None:
        with self._lock:
            self._sessions.discard(sess)

    def _accept_loop(self) -> None:
        assert self._sock is not None
        assert self._wake is not None
        sel = selectors.PollSelector()
        try:
            sel.register(self._wake.read_fd, selectors.EVENT_READ, "wake")
            sel.register(self._sock, selectors.EVENT_READ, "listen")
            while not self._stopped:
                try:
                    ready = sel.select()
                except InterruptedError:
                    continue
                for key, _ in ready:
                    if key.data == "wake":
                        self._wake.drain()
                    elif key.data == "listen":
                        self._accept_pending()
        finally:
            try:
                sel.close()
            except Exception:
                pass
            try:
                self._sock.close()
            except OSError:
                pass
            self._wake.close()

    def _is_stopped(self) -> bool:
        return self._stopped

    def _accept_pending(self) -> None:
        assert self._sock is not None
        while not self._is_stopped():
            try:
                conn_sock, _ = self._sock.accept()
            except BlockingIOError:
                return
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    return
                return
            sess = H2ConnectionLoop(
                conn_sock,
                is_server=True,
                on_request=self._on_request,
                on_closed=self._on_session_closed,
            )
            with self._lock:
                if self._is_stopped():
                    sess.close(graceful=False)
                else:
                    self._sessions.add(sess)
