"""Windows named pipe server/connection via Cosmopolitan ctypes (CDLL + NTSTATUS)."""

from __future__ import annotations

import ctypes
import threading
from typing import Any

from devtools_common.platform import is_windows

_PIPE_BUFFER_SIZE = 65536
_SDDL_OWNER_ONLY = "D:P(A;;GA;;;OW)"
_SDDL_REVISION_1 = 1

_PIPE_ACCESS_DUPLEX = 0x00000003
_FILE_FLAG_OVERLAPPED = 0x40000000
_FILE_FLAG_FIRST_PIPE_INSTANCE = 0x00080000
_PIPE_TYPE_MESSAGE = 0x00000004
_PIPE_READMODE_MESSAGE = 0x00000002
_PIPE_REJECT_REMOTE_CLIENTS = 0x00000008
_PIPE_UNLIMITED_INSTANCES = 255

_WAIT_OBJECT_0 = 0
_INFINITE = 0xFFFFFFFF
_INVALID_HANDLE = ctypes.c_void_p(-1).value

# Kernel NTSTATUS values written directly into OVERLAPPED.Internal by the Windows I/O manager.
STATUS_SUCCESS = 0x00000000
STATUS_PENDING = 0x00000103
STATUS_BUFFER_OVERFLOW = 0x80000005
STATUS_END_OF_FILE = 0xC0000011
STATUS_PIPE_CONNECTED = 0xC00000AD
STATUS_PIPE_DISCONNECTED = 0xC00000B0
STATUS_PIPE_CLOSING = 0xC00000B1
STATUS_CANCELLED = 0xC0000120
STATUS_PIPE_BROKEN = 0xC000014B
_UNSET_STATUS = 0xFFFFFFFF

_EOF_STATUSES = frozenset(
    {
        STATUS_END_OF_FILE,
        STATUS_PIPE_DISCONNECTED,
        STATUS_PIPE_CLOSING,
        STATUS_PIPE_BROKEN,
    }
)


class OVERLAPPED(ctypes.Structure):
    """Win64 OVERLAPPED (32 bytes): Internal carries NTSTATUS, InternalHigh carries byte count."""

    _fields_ = [
        ("Internal", ctypes.c_uint64),
        ("InternalHigh", ctypes.c_uint64),
        ("Offset", ctypes.c_uint32),
        ("OffsetHigh", ctypes.c_uint32),
        ("hEvent", ctypes.c_void_p),
    ]


class SECURITY_ATTRIBUTES(ctypes.Structure):
    """Win64 SECURITY_ATTRIBUTES (24 bytes)."""

    _fields_ = [
        ("nLength", ctypes.c_uint32),
        ("lpSecurityDescriptor", ctypes.c_void_p),
        ("bInheritHandle", ctypes.c_int32),
    ]


def _utf16z(text: str) -> bytes:
    """Encode Python str to NUL-terminated UTF-16LE (Cosmopolitan wchar_t is 32-bit, not 16-bit)."""
    return text.encode("utf-16-le") + b"\x00\x00"


class _Win32Api:
    """Lazy-loaded kernel32.dll and advapi32.dll bindings via ctypes.CDLL (cosmo_dltramp)."""

    def __init__(self) -> None:
        if not is_windows():
            raise OSError("Windows named pipes are only supported on Windows")
        self.kernel32: Any = ctypes.CDLL("kernel32.dll")
        self.advapi32: Any = ctypes.CDLL("advapi32.dll")

        self.convert_sddl = self.advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW
        self.convert_sddl.argtypes = [
            ctypes.c_char_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_uint32),
        ]
        self.convert_sddl.restype = ctypes.c_int32

        self.local_free = self.kernel32.LocalFree
        self.local_free.argtypes = [ctypes.c_void_p]
        self.local_free.restype = ctypes.c_void_p

        self.create_event = self.kernel32.CreateEventW
        self.create_event.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int32,
            ctypes.c_int32,
            ctypes.c_char_p,
        ]
        self.create_event.restype = ctypes.c_void_p

        self.set_event = self.kernel32.SetEvent
        self.set_event.argtypes = [ctypes.c_void_p]
        self.set_event.restype = ctypes.c_int32

        self.reset_event = self.kernel32.ResetEvent
        self.reset_event.argtypes = [ctypes.c_void_p]
        self.reset_event.restype = ctypes.c_int32

        self.close_handle = self.kernel32.CloseHandle
        self.close_handle.argtypes = [ctypes.c_void_p]
        self.close_handle.restype = ctypes.c_int32

        self.create_named_pipe = self.kernel32.CreateNamedPipeW
        self.create_named_pipe.argtypes = [
            ctypes.c_char_p,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.POINTER(SECURITY_ATTRIBUTES),
        ]
        self.create_named_pipe.restype = ctypes.c_void_p

        self.connect_named_pipe = self.kernel32.ConnectNamedPipe
        self.connect_named_pipe.argtypes = [ctypes.c_void_p, ctypes.POINTER(OVERLAPPED)]
        self.connect_named_pipe.restype = ctypes.c_int32

        self.disconnect_named_pipe = self.kernel32.DisconnectNamedPipe
        self.disconnect_named_pipe.argtypes = [ctypes.c_void_p]
        self.disconnect_named_pipe.restype = ctypes.c_int32

        self.cancel_io_ex = self.kernel32.CancelIoEx
        self.cancel_io_ex.argtypes = [ctypes.c_void_p, ctypes.POINTER(OVERLAPPED)]
        self.cancel_io_ex.restype = ctypes.c_int32

        self.wait_multiple = self.kernel32.WaitForMultipleObjects
        self.wait_multiple.argtypes = [
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.c_int32,
            ctypes.c_uint32,
        ]
        self.wait_multiple.restype = ctypes.c_uint32

        self.get_overlapped_result = self.kernel32.GetOverlappedResult
        self.get_overlapped_result.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(OVERLAPPED),
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.c_int32,
        ]
        self.get_overlapped_result.restype = ctypes.c_int32

        self.read_file = self.kernel32.ReadFile
        self.read_file.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(OVERLAPPED),
        ]
        self.read_file.restype = ctypes.c_int32

        self.write_file = self.kernel32.WriteFile
        self.write_file.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(OVERLAPPED),
        ]
        self.write_file.restype = ctypes.c_int32


_API_LOCK = threading.Lock()
_API_INSTANCE: _Win32Api | None = None


def _api() -> _Win32Api:
    global _API_INSTANCE
    with _API_LOCK:
        if _API_INSTANCE is None:
            _API_INSTANCE = _Win32Api()
        return _API_INSTANCE


def _wait_overlapped(
    api: _Win32Api,
    handle: int,
    ov: OVERLAPPED,
    io_event: int,
    cancel_event: int,
) -> tuple[int, int, bool]:
    """Wait for pending overlapped I/O or cancel_event; returns (ntstatus, transferred, cancelled)."""
    handles = (ctypes.c_void_p * 2)(ctypes.c_void_p(io_event), ctypes.c_void_p(cancel_event))
    rc = int(api.wait_multiple(2, handles, 0, _INFINITE))
    if rc != _WAIT_OBJECT_0:
        api.cancel_io_ex(ctypes.c_void_p(handle), ctypes.byref(ov))
        dummy = ctypes.c_uint32(0)
        # Wait until the kernel finishes touching `ov` and any caller I/O buffer before returning.
        api.get_overlapped_result(ctypes.c_void_p(handle), ctypes.byref(ov), ctypes.byref(dummy), 1)
        return STATUS_CANCELLED, 0, True

    transferred = ctypes.c_uint32(0)
    api.get_overlapped_result(
        ctypes.c_void_p(handle), ctypes.byref(ov), ctypes.byref(transferred), 0
    )
    status = int(ov.Internal) & 0xFFFFFFFF
    count = int(transferred.value) if transferred.value else int(ov.InternalHigh)
    return status, count, status == STATUS_CANCELLED


class NamedPipeConn:
    """Message-mode Windows named pipe connection supporting go-winio 0-byte write half-close."""

    def __init__(self, api: _Win32Api, handle: int) -> None:
        self._api = api
        self._handle: int | None = handle
        self._cancel_event: int = int(api.create_event(None, 1, 0, None) or 0)
        if not self._cancel_event:
            api.disconnect_named_pipe(ctypes.c_void_p(handle))
            api.close_handle(ctypes.c_void_p(handle))
            raise OSError("CreateEventW failed for named pipe connection")
        self._write_lock = threading.Lock()
        self._io_lock = threading.Lock()
        self._closed = False
        self._active_ops = 0
        self._handles_closed = False

    def _is_closed(self) -> bool:
        return self._closed

    def _begin_io(self) -> tuple[int, int] | None:
        with self._io_lock:
            if self._closed or self._handle is None or not self._cancel_event:
                return None
            self._active_ops += 1
            return self._handle, self._cancel_event

    def _end_io(self) -> None:
        handle_to_close: int | None = None
        event_to_close = 0
        with self._io_lock:
            self._active_ops -= 1
            if self._closed and self._active_ops == 0 and not self._handles_closed:
                self._handles_closed = True
                handle_to_close = self._handle
                self._handle = None
                event_to_close = self._cancel_event
                self._cancel_event = 0
        if handle_to_close is not None:
            self._api.disconnect_named_pipe(ctypes.c_void_p(handle_to_close))
            self._api.close_handle(ctypes.c_void_p(handle_to_close))
        if event_to_close:
            self._api.close_handle(ctypes.c_void_p(event_to_close))

    def read(self, size: int = _PIPE_BUFFER_SIZE) -> bytes:
        """Read next chunk from named pipe; returns b'' on EOF or cancellation."""
        acquired = self._begin_io()
        if acquired is None:
            return b""
        handle, cancel_event = acquired
        try:
            cap = max(1, min(size, _PIPE_BUFFER_SIZE))
            io_event = int(self._api.create_event(None, 1, 0, None) or 0)
            if not io_event:
                raise OSError("CreateEventW failed for named pipe read")
            try:
                buf = ctypes.create_string_buffer(cap)
                ov = OVERLAPPED()
                ov.Internal = _UNSET_STATUS
                ov.hEvent = ctypes.c_void_p(io_event)
                got = ctypes.c_uint32(0)
                ok = int(
                    self._api.read_file(
                        ctypes.c_void_p(handle),
                        buf,
                        cap,
                        ctypes.byref(got),
                        ctypes.byref(ov),
                    )
                )
                if ok != 0:
                    count = int(got.value)
                    return bytes(buf.raw[:count]) if count > 0 else b""

                status = int(ov.Internal) & 0xFFFFFFFF
                if status == STATUS_PENDING:
                    status, count, cancelled = _wait_overlapped(
                        self._api, handle, ov, io_event, cancel_event
                    )
                    if cancelled:
                        return b""
                    if status in (STATUS_SUCCESS, STATUS_BUFFER_OVERFLOW):
                        return bytes(buf.raw[:count]) if count > 0 else b""
                    if status in _EOF_STATUSES:
                        return b""
                    raise OSError(f"Named pipe ReadFile failed: NTSTATUS=0x{status:08x}")

                if status in (STATUS_SUCCESS, STATUS_BUFFER_OVERFLOW):
                    count = int(got.value) if got.value else int(ov.InternalHigh)
                    return bytes(buf.raw[:count]) if count > 0 else b""
                if status in _EOF_STATUSES or status == STATUS_CANCELLED:
                    return b""
                raise OSError(f"Named pipe ReadFile failed: NTSTATUS=0x{status:08x}")
            finally:
                self._api.close_handle(ctypes.c_void_p(io_event))
        finally:
            self._end_io()

    def write(self, data: bytes) -> None:
        if not data:
            return
        with self._write_lock:
            acquired = self._begin_io()
            if acquired is None:
                raise BrokenPipeError("named pipe is closed")
            handle, cancel_event = acquired
            try:
                offset = 0
                total = len(data)
                while offset < total:
                    if self._is_closed():
                        raise BrokenPipeError("named pipe is closed")
                    chunk = data[offset : offset + _PIPE_BUFFER_SIZE]
                    n = self._write_raw(handle, cancel_event, chunk)
                    if n <= 0:
                        raise BrokenPipeError("named pipe write returned 0 bytes")
                    offset += n
            finally:
                self._end_io()

    def shutdown_write(self) -> None:
        """Send 0-byte message representing write half-close (go-winio convention)."""
        with self._write_lock:
            acquired = self._begin_io()
            if acquired is None:
                return
            handle, cancel_event = acquired
            try:
                self._write_raw(handle, cancel_event, b"")
            except OSError:
                pass
            finally:
                self._end_io()

    def _write_raw(self, handle: int, cancel_event: int, chunk: bytes) -> int:
        io_event = int(self._api.create_event(None, 1, 0, None) or 0)
        if not io_event:
            raise OSError("CreateEventW failed for named pipe write")
        try:
            buf = (
                ctypes.create_string_buffer(chunk, len(chunk))
                if chunk
                else ctypes.create_string_buffer(1)
            )
            ov = OVERLAPPED()
            ov.Internal = _UNSET_STATUS
            ov.hEvent = ctypes.c_void_p(io_event)
            written = ctypes.c_uint32(0)
            ok = int(
                self._api.write_file(
                    ctypes.c_void_p(handle),
                    buf,
                    len(chunk),
                    ctypes.byref(written),
                    ctypes.byref(ov),
                )
            )
            if ok != 0:
                return int(written.value)

            status = int(ov.Internal) & 0xFFFFFFFF
            if status == STATUS_PENDING:
                status, count, cancelled = _wait_overlapped(
                    self._api, handle, ov, io_event, cancel_event
                )
                if cancelled:
                    raise BrokenPipeError("named pipe write cancelled")
                if status == STATUS_SUCCESS:
                    return count
                raise OSError(f"Named pipe WriteFile failed: NTSTATUS=0x{status:08x}")

            if status == STATUS_SUCCESS:
                return int(written.value) if written.value else int(ov.InternalHigh)
            raise OSError(f"Named pipe WriteFile failed: NTSTATUS=0x{status:08x}")
        finally:
            self._api.close_handle(ctypes.c_void_p(io_event))

    def close(self) -> None:
        with self._io_lock:
            if self._closed:
                return
            self._closed = True
            self._active_ops += 1
            handle = self._handle
            cancel_event = self._cancel_event
        try:
            if cancel_event:
                self._api.set_event(ctypes.c_void_p(cancel_event))
            if handle is not None:
                self._api.cancel_io_ex(ctypes.c_void_p(handle), None)
        finally:
            self._end_io()


class NamedPipeServer:
    """Owner-restricted Windows named pipe listener with cancellable overlapped accept."""

    def __init__(self, path: str) -> None:
        self._api = _api()
        self._path = path
        self._path_u16 = _utf16z(path)
        self._stop_event: int = int(self._api.create_event(None, 1, 0, None) or 0)
        if not self._stop_event:
            raise OSError("CreateEventW failed for NamedPipeServer")
        self._io_lock = threading.Lock()
        self._closed = False
        self._active_ops = 0
        self._handles_closed = False
        try:
            self._pending_handle: int | None = self._create_instance(first=True)
        except Exception:
            self._api.close_handle(ctypes.c_void_p(self._stop_event))
            self._stop_event = 0
            raise

    def _create_instance(self, *, first: bool) -> int:
        sd = ctypes.c_void_p(0)
        ok = int(
            self._api.convert_sddl(
                _utf16z(_SDDL_OWNER_ONLY),
                _SDDL_REVISION_1,
                ctypes.byref(sd),
                None,
            )
        )
        if ok == 0 or not sd.value:
            raise OSError("ConvertStringSecurityDescriptorToSecurityDescriptorW failed")

        sa = SECURITY_ATTRIBUTES()
        sa.nLength = ctypes.sizeof(SECURITY_ATTRIBUTES)
        sa.lpSecurityDescriptor = sd.value
        sa.bInheritHandle = 0

        open_mode = _PIPE_ACCESS_DUPLEX | _FILE_FLAG_OVERLAPPED
        if first:
            open_mode |= _FILE_FLAG_FIRST_PIPE_INSTANCE
        pipe_mode = _PIPE_TYPE_MESSAGE | _PIPE_READMODE_MESSAGE | _PIPE_REJECT_REMOTE_CLIENTS
        try:
            handle = self._api.create_named_pipe(
                self._path_u16,
                open_mode,
                pipe_mode,
                _PIPE_UNLIMITED_INSTANCES,
                _PIPE_BUFFER_SIZE,
                _PIPE_BUFFER_SIZE,
                0,
                ctypes.byref(sa),
            )
        finally:
            self._api.local_free(sd)

        if handle is None or handle == _INVALID_HANDLE:
            raise OSError(f'CreateNamedPipeW failed for "{self._path}"')
        return int(handle)

    def _is_closed(self) -> bool:
        return self._closed

    def _end_op(self) -> None:
        pending_to_close: int | None = None
        stop_to_close = 0
        with self._io_lock:
            self._active_ops -= 1
            if self._closed and self._active_ops == 0 and not self._handles_closed:
                self._handles_closed = True
                pending_to_close = self._pending_handle
                self._pending_handle = None
                stop_to_close = self._stop_event
                self._stop_event = 0
        if pending_to_close is not None:
            self._api.close_handle(ctypes.c_void_p(pending_to_close))
        if stop_to_close:
            self._api.close_handle(ctypes.c_void_p(stop_to_close))

    def _stash_pending(self, next_handle: int | None) -> tuple[bool, int | None]:
        with self._io_lock:
            if self._closed:
                return True, next_handle
            if next_handle is not None:
                if self._pending_handle is None:
                    self._pending_handle = next_handle
                else:
                    return False, next_handle
            return False, None

    def accept(self) -> NamedPipeConn | None:
        """Accept next client connection; returns None once server is closed."""
        with self._io_lock:
            if self._closed or not self._stop_event:
                return None
            self._active_ops += 1
            handle = self._pending_handle
            self._pending_handle = None
            stop_event = self._stop_event

        try:
            if handle is None:
                if self._is_closed():
                    return None
                handle = self._create_instance(first=False)
                if self._is_closed():
                    self._api.close_handle(ctypes.c_void_p(handle))
                    return None

            io_event = int(self._api.create_event(None, 1, 0, None) or 0)
            if not io_event:
                self._api.close_handle(ctypes.c_void_p(handle))
                raise OSError("CreateEventW failed for ConnectNamedPipe")

            try:
                ov = OVERLAPPED()
                ov.Internal = _UNSET_STATUS
                ov.hEvent = ctypes.c_void_p(io_event)
                ok = int(self._api.connect_named_pipe(ctypes.c_void_p(handle), ctypes.byref(ov)))
                if ok == 0:
                    status = int(ov.Internal) & 0xFFFFFFFF
                    if status == STATUS_PENDING:
                        status, _, cancelled = _wait_overlapped(
                            self._api, handle, ov, io_event, stop_event
                        )
                        if cancelled:
                            self._api.close_handle(ctypes.c_void_p(handle))
                            return None
                        if status not in (STATUS_SUCCESS, STATUS_PIPE_CONNECTED):
                            self._api.close_handle(ctypes.c_void_p(handle))
                            raise OSError(f"ConnectNamedPipe failed: NTSTATUS=0x{status:08x}")
                    elif status not in (STATUS_SUCCESS, STATUS_PIPE_CONNECTED):
                        self._api.close_handle(ctypes.c_void_p(handle))
                        raise OSError(f"ConnectNamedPipe failed: NTSTATUS=0x{status:08x}")
            finally:
                self._api.close_handle(ctypes.c_void_p(io_event))

            if self._is_closed():
                self._api.disconnect_named_pipe(ctypes.c_void_p(handle))
                self._api.close_handle(ctypes.c_void_p(handle))
                return None

            next_handle: int | None = None
            try:
                next_handle = self._create_instance(first=False)
            except OSError:
                next_handle = None

            drop_handle, drop_next = self._stash_pending(next_handle)

            if drop_next is not None:
                self._api.close_handle(ctypes.c_void_p(drop_next))
            if drop_handle:
                self._api.disconnect_named_pipe(ctypes.c_void_p(handle))
                self._api.close_handle(ctypes.c_void_p(handle))
                return None

            return NamedPipeConn(self._api, handle)
        finally:
            self._end_op()

    def close(self) -> None:
        with self._io_lock:
            if self._closed:
                return
            self._closed = True
            self._active_ops += 1
            pending = self._pending_handle
            self._pending_handle = None
            stop_event = self._stop_event
        try:
            if stop_event:
                self._api.set_event(ctypes.c_void_p(stop_event))
            if pending is not None:
                self._api.cancel_io_ex(ctypes.c_void_p(pending), None)
                self._api.close_handle(ctypes.c_void_p(pending))
        finally:
            self._end_op()
