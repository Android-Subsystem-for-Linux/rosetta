"""Minimal h2c gRPC server and bidirectional framing for RunscEdge/Attach."""

from __future__ import annotations

import struct
import threading
from collections.abc import Callable
from dataclasses import dataclass

from rosetta.runsc import runsc_pb2

from .h2_stream import H2Stream, H2StreamError, HeaderList, header_value, header_values
from .h2_transport import H2Server
from .io_util import message_of
from .platform_util import CancelToken

ATTACH_PATH = "/rosetta.runsc.RunscEdge/Attach"
TOKEN_HEADER = "x-rosetta-token"
_MAX_GRPC_MESSAGE_BYTES = 32 * 1024 * 1024


class Code:
    OK = 0
    CANCELLED = 1
    INVALID_ARGUMENT = 3
    ALREADY_EXISTS = 6
    ABORTED = 10
    UNIMPLEMENTED = 12
    INTERNAL = 13
    UNAVAILABLE = 14
    UNAUTHENTICATED = 16


@dataclass(frozen=True)
class Status:
    code: int
    message: str


def ok() -> Status:
    return Status(Code.OK, "")


def failed(code: int, message: str) -> Status:
    return Status(code, message)


def encode_grpc_message(message: str) -> str:
    """Percent-encode non-printable ASCII and '%' per gRPC HTTP/2 spec §6.1."""
    out: list[str] = []
    for byte in message.encode("utf-8"):
        if 0x20 <= byte <= 0x7E and byte != 0x25:
            out.append(chr(byte))
        else:
            out.append(f"%{byte:02X}")
    return "".join(out)


def frame_message(payload: bytes) -> bytes:
    """Pack one uncompressed gRPC frame: 1-byte flag (0) + 4-byte BE length + payload."""
    return struct.pack(">BI", 0, len(payload)) + payload


class MessageReader:
    """Incremental gRPC length-prefixed frame decoder rejecting compression and >32 MiB frames."""

    def __init__(self) -> None:
        self._buf = bytearray()

    def push(self, chunk: bytes) -> list[bytes]:
        if not chunk:
            return []
        self._buf.extend(chunk)
        messages: list[bytes] = []
        while len(self._buf) >= 5:
            compressed = self._buf[0]
            if compressed != 0:
                raise ValueError("compressed gRPC frames are not supported")
            length = struct.unpack_from(">I", self._buf, 1)[0]
            if length > _MAX_GRPC_MESSAGE_BYTES:
                raise ValueError(f"gRPC message exceeds maximum length ({length})")
            if len(self._buf) < 5 + length:
                break
            messages.append(bytes(self._buf[5 : 5 + length]))
            del self._buf[: 5 + length]
        return messages

    @property
    def has_partial_bytes(self) -> bool:
        return len(self._buf) > 0


@dataclass(frozen=True)
class RecvResult:
    frame: runsc_pb2.UpFrame | None
    error: str


class AttachServerStream:
    """Server-side bidirectional RunscEdge/Attach stream over H2Stream."""

    def __init__(self, stream: H2Stream, headers: HeaderList) -> None:
        self._stream = stream
        self.tokens: list[str] = header_values(headers, TOKEN_HEADER)
        self.cancel = CancelToken()
        self._reader = MessageReader()
        self._pending: list[runsc_pb2.UpFrame] = []
        self._send_lock = threading.Lock()
        self._headers_sent = False
        self._finished = False
        stream.add_close_callback(self._on_stream_close)

    def _on_stream_close(self, code: int) -> None:
        reason = f"stream reset: {code}" if code != 0 else "context canceled"
        self.cancel.cancel(reason)

    def recv(self) -> RecvResult:
        if self._pending:
            return RecvResult(self._pending.pop(0), "")
        while True:
            try:
                chunk = self._stream.read(self.cancel)
            except H2StreamError as exc:
                self.cancel.cancel(message_of(exc))
                return RecvResult(None, message_of(exc))
            if not chunk:
                if self._reader.has_partial_bytes:
                    self.cancel.cancel("unexpected EOF")
                    return RecvResult(None, "unexpected EOF")
                return RecvResult(None, "context canceled" if self.cancel.cancelled else "EOF")
            try:
                for payload in self._reader.push(chunk):
                    frame = runsc_pb2.UpFrame()
                    frame.ParseFromString(payload)
                    self._pending.append(frame)
            except Exception as exc:
                msg = message_of(exc)
                self.cancel.cancel(msg)
                return RecvResult(None, msg)
            if self._pending:
                return RecvResult(self._pending.pop(0), "")

    def send(self, frame: runsc_pb2.DownFrame) -> bool:
        with self._send_lock:
            if self._finished or self._stream.closed:
                return False
            self._ensure_headers_locked()
            return self._stream.write(frame_message(frame.SerializeToString()))

    def finish(self, status: Status) -> None:
        with self._send_lock:
            if self._finished:
                return
            self._finished = True
            trailers: HeaderList = [("grpc-status", str(status.code))]
            if status.message:
                trailers.append(("grpc-message", encode_grpc_message(status.message)))
            try:
                if self._headers_sent:
                    self._stream.send_trailers(trailers)
                else:
                    self._stream.respond(
                        [
                            (":status", "200"),
                            ("content-type", "application/grpc"),
                            *trailers,
                        ],
                        end_stream=True,
                    )
            except Exception:
                pass
        self.cancel.cancel("finished")

    def _ensure_headers_locked(self) -> None:
        if self._headers_sent:
            return
        self._headers_sent = True
        self._stream.respond(
            [
                (":status", "200"),
                ("content-type", "application/grpc"),
            ],
            end_stream=False,
        )


AttachHandler = Callable[[AttachServerStream], Status]


class GrpcServer:
    """Minimal h2c gRPC server serving only POST /rosetta.runsc.RunscEdge/Attach."""

    def __init__(self, handler: AttachHandler) -> None:
        self._handler = handler
        self._server = H2Server(self._on_request)
        self._threads_lock = threading.Lock()
        self._threads: set[threading.Thread] = set()

    def start(self, port: int = 0) -> int:
        return self._server.start(host="127.0.0.1", port=port, backlog=64)

    @property
    def port(self) -> int:
        return self._server.port

    def stop(self, *, graceful: bool = False) -> None:
        self._server.stop(graceful=graceful)
        with self._threads_lock:
            threads = list(self._threads)
        for t in threads:
            if threading.current_thread() is not t:
                t.join(timeout=2.0)

    def _on_request(self, stream: H2Stream, headers: HeaderList) -> None:
        method = header_value(headers, ":method")
        req_path = header_value(headers, ":path")
        if method != "POST" or req_path != ATTACH_PATH:
            stream.respond(
                [
                    (":status", "200"),
                    ("content-type", "application/grpc"),
                    ("grpc-status", str(Code.UNIMPLEMENTED)),
                    ("grpc-message", encode_grpc_message("unknown method")),
                ],
                end_stream=True,
            )
            return

        rpc_stream = AttachServerStream(stream, headers)

        def _worker() -> None:
            try:
                status = self._handler(rpc_stream)
                rpc_stream.finish(status)
            except Exception as exc:
                rpc_stream.finish(failed(Code.INTERNAL, message_of(exc)))
            finally:
                with self._threads_lock:
                    self._threads.discard(threading.current_thread())

        t = threading.Thread(target=_worker, name="devtools-grpc-rpc", daemon=True)
        with self._threads_lock:
            self._threads.add(t)
        t.start()
