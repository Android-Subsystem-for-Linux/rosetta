"""devtools docker: local Unix socket / Windows named pipe to device HTTP/2 CONNECT tunnel."""

from __future__ import annotations

import errno
import os
import selectors
import socket
import threading
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Protocol

from ..adb import Device
from ..flags import FlagSet, HelpSignal
from ..h2_stream import H2Stream, H2StreamError, header_value
from ..h2_transport import H2ConnectionLoop
from ..io_util import DevToolsError, UsageError, err_line, message_of, out, out_line, trim_space
from ..net_addr import listen_unix_socket, remove_unix_socket
from ..npipe_win import NamedPipeServer
from ..platform_util import CancelToken, is_windows
from ..subprocess_util import exec_file

_TUNNEL_REMOTE = "localabstract:com.github.rosetta.app.docker"
_DOCKER_USAGE = (
    "devtools docker [--socket <本机地址>] [--context <名字>]\n"
    "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。\n"
    "Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\\\.\\pipe\\rosetta-docker。"
)
_RELAY_CHUNK_BYTES = 65536


class LocalConn(Protocol):
    def read(self, size: int = _RELAY_CHUNK_BYTES) -> bytes: ...
    def write(self, data: bytes) -> None: ...
    def shutdown_write(self) -> None: ...
    def close(self) -> None: ...


class _PosixSocketConn:
    def __init__(self, sock: socket.socket) -> None:
        sock.setblocking(True)
        self._sock = sock
        self._lock = threading.Lock()
        self._closed = False

    def read(self, size: int = _RELAY_CHUNK_BYTES) -> bytes:
        try:
            return self._sock.recv(size)
        except OSError:
            return b""

    def write(self, data: bytes) -> None:
        if not data:
            return
        self._sock.sendall(data)

    def shutdown_write(self) -> None:
        try:
            self._sock.shutdown(socket.SHUT_WR)
        except OSError:
            pass

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
        try:
            self._sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self._sock.close()
        except OSError:
            pass


class LocalListener(Protocol):
    def accept(self) -> LocalConn | None: ...
    def close(self) -> None: ...


class _UnixListener:
    def __init__(self, path: str) -> None:
        self._path = path
        self._sock = listen_unix_socket(path, backlog=128)
        r_fd, w_fd = os.pipe()
        os.set_blocking(r_fd, False)
        os.set_blocking(w_fd, False)
        self._wake_r = r_fd
        self._wake_w = w_fd
        self._lock = threading.Lock()
        self._closed = False

    def accept(self) -> LocalConn | None:
        sel = selectors.PollSelector()
        try:
            sel.register(self._wake_r, selectors.EVENT_READ, "wake")
            sel.register(self._sock, selectors.EVENT_READ, "sock")
            while not self._closed:
                try:
                    ready = sel.select()
                except InterruptedError:
                    continue
                for key, _ in ready:
                    if key.data == "wake":
                        return None
                    try:
                        conn, _ = self._sock.accept()
                        return _PosixSocketConn(conn)
                    except BlockingIOError:
                        continue
                    except OSError as exc:
                        if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                            continue
                        return None
            return None
        finally:
            try:
                sel.close()
            except Exception:
                pass

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            wake_w = self._wake_w
            wake_r = self._wake_r
            self._wake_w = -1
            self._wake_r = -1
        if wake_w >= 0:
            try:
                os.write(wake_w, b"\x01")
            except OSError:
                pass
            try:
                os.close(wake_w)
            except OSError:
                pass
        if wake_r >= 0:
            try:
                os.close(wake_r)
            except OSError:
                pass
        try:
            self._sock.close()
        except OSError:
            pass
        remove_unix_socket(self._path)


@dataclass(frozen=True)
class OpenConnectResult:
    stream: H2Stream
    status: int


def _dial_tcp(host: str, port: int, timeout_sec: float, cancel: CancelToken) -> socket.socket:
    if cancel.cancelled:
        raise RuntimeError("cancelled")
    family = socket.AF_INET6 if ":" in host else socket.AF_INET
    sock = socket.socket(family, socket.SOCK_STREAM)
    sock.settimeout(timeout_sec)

    def _on_cancel() -> None:
        try:
            sock.close()
        except OSError:
            pass

    unreg = cancel.add_callback(_on_cancel)
    try:
        sock.connect((host, port))
        if cancel.is_cancelled():
            sock.close()
            raise RuntimeError("cancelled")
        return sock
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        if cancel.is_cancelled():
            raise RuntimeError("cancelled")
        raise
    finally:
        unreg()


class H2ConnectPool:
    """Multiplexes RFC 9113 §8.5 CONNECT streams on one h2c connection with stale reconnect."""

    def __init__(self, host: str, port: int) -> None:
        self._host = host
        self._port = port
        self._lock = threading.Lock()
        self._active: H2ConnectionLoop | None = None
        self._closed = False

    def open_connect(self, authority: str, cancel: CancelToken) -> OpenConnectResult:
        for _ in range(2):
            if self._closed or cancel.cancelled:
                raise RuntimeError("cancelled")
            conn, reused = self._acquire_connection(cancel)
            try:
                return self._open_stream_on(conn, authority, cancel)
            except Exception:
                if not reused or cancel.cancelled or self._closed:
                    raise
                with self._lock:
                    if self._active is conn:
                        self._active = None
                conn.close(graceful=False)
        raise RuntimeError("HTTP/2 CONNECT failed")

    def _is_closed(self) -> bool:
        return self._closed

    def _acquire_connection(self, cancel: CancelToken) -> tuple[H2ConnectionLoop, bool]:
        with self._lock:
            if self._is_closed():
                raise RuntimeError("cancelled")
            if self._active is not None and not self._active.closed:
                return self._active, True

        sock = _dial_tcp(self._host, self._port, 5.0, cancel)
        conn = H2ConnectionLoop(sock, is_server=False, on_closed=self._on_conn_closed)
        with self._lock:
            if self._is_closed():
                conn.close(graceful=False)
                raise RuntimeError("cancelled")
            if self._active is not None and not self._active.closed:
                conn.close(graceful=False)
                return self._active, True
            self._active = conn
            return conn, False

    def _on_conn_closed(self, conn: H2ConnectionLoop) -> None:
        with self._lock:
            if self._active is conn:
                self._active = None

    def close_all(self) -> None:
        with self._lock:
            self._closed = True
            conn = self._active
            self._active = None
        if conn is not None:
            conn.close(graceful=False)

    def _open_stream_on(
        self,
        conn: H2ConnectionLoop,
        authority: str,
        cancel: CancelToken,
    ) -> OpenConnectResult:
        # RFC 9113 §8.5: CONNECT carries only :method and :authority (no :scheme or :path).
        stream = conn.request(
            [
                (":method", "CONNECT"),
                (":authority", authority),
            ],
            end_stream=False,
        )
        try:
            headers = stream.wait_response(cancel)
        except Exception:
            stream.close()
            raise
        raw_status = header_value(headers, ":status") or "0"
        try:
            status = int(raw_status, 10)
        except ValueError:
            status = 0
        return OpenConnectResult(stream=stream, status=status)


def default_docker_socket() -> str:
    if is_windows():
        return r"\\.\pipe\rosetta-docker"
    home = os.environ.get("HOME", "")
    if home == "":
        raise DevToolsError("devtools docker: $HOME is not defined")
    return os.path.join(home, ".rosetta", "docker.sock")


def listen_docker_local(address: str) -> tuple[LocalListener, str]:
    if is_windows():
        if not address.startswith("\\\\.\\pipe\\"):
            raise DevToolsError(
                f'Windows 上 --socket 须为命名管道 \\\\.\\pipe\\<名字>，收到 "{address}"'
            )
        server = NamedPipeServer(address)
        endpoint = "npipe:///" + address.replace("\\", "/")
        return server, endpoint
    abs_path = os.path.abspath(address)
    listener = _UnixListener(abs_path)
    return listener, f"unix://{abs_path}"


def run_docker(args: Sequence[str], serial: str, cancel: CancelToken) -> int:
    default_sock = default_docker_socket()
    flags = FlagSet("devtools docker", _DOCKER_USAGE)
    flags.string("socket", default_sock, "本机 `地址`：Unix socket 路径或 Windows 命名管道")
    flags.string("context", "rosetta", "指向该地址的 docker context `名字`")
    try:
        rest = flags.parse(args)
    except HelpSignal:
        out(flags.usage_text())
        return 0
    if rest:
        raise UsageError(f"devtools docker: 多余的参数 [{' '.join(rest)}]")

    socket_address = flags.get_string("socket")
    context_name = flags.get_string("context")

    device = Device(serial)
    device.resolve(cancel)
    device.start_supervisor(cancel)
    forward_port = device.forward(_TUNNEL_REMOTE, cancel)

    try:
        listener, endpoint = listen_docker_local(socket_address)
    except Exception as exc:
        _safe_remove_forward(device, forward_port)
        raise DevToolsError(f"devtools docker: {message_of(exc)}") from exc

    pool = H2ConnectPool("127.0.0.1", forward_port)
    active_lock = threading.Lock()
    active_conns: set[LocalConn] = set()
    active_threads: set[threading.Thread] = set()
    unreg_cancel = cancel.add_callback(listener.close)

    def _accept_loop() -> None:
        while not cancel.is_cancelled():
            try:
                conn = listener.accept()
            except Exception as exc:
                if not cancel.is_cancelled():
                    err_line(f"devtools docker: {message_of(exc)}")
                break
            if conn is None:
                break

            def _worker(local_conn: LocalConn) -> None:
                try:
                    _relay_docker_conn(local_conn, pool, device, cancel)
                finally:
                    with active_lock:
                        active_conns.discard(local_conn)
                        active_threads.discard(threading.current_thread())

            t = threading.Thread(
                target=_worker, args=(conn,), name="devtools-docker-relay", daemon=True
            )
            with active_lock:
                if cancel.is_cancelled():
                    conn.close()
                    break
                active_conns.add(conn)
                active_threads.add(t)
            t.start()

    try:
        _configure_docker_context(context_name, device.serial, endpoint, cancel)
        out_line(f"docker --context {context_name} ...  或  export DOCKER_HOST={endpoint}")
        accept_thread = threading.Thread(target=_accept_loop, name="devtools-docker-accept", daemon=True)
        accept_thread.start()
        cancel.wait()
        return 0
    finally:
        unreg_cancel()
        listener.close()
        with active_lock:
            conns_snapshot = list(active_conns)
            threads_snapshot = list(active_threads)
        for conn in conns_snapshot:
            conn.close()
        pool.close_all()
        for t in threads_snapshot:
            t.join(timeout=2.0)
        _safe_remove_forward(device, forward_port)


def _read_error_body(stream: H2Stream, limit: int, cancel: CancelToken) -> str:
    buf = bytearray()
    while len(buf) < limit and not cancel.cancelled:
        try:
            chunk = stream.read(cancel)
        except H2StreamError:
            break
        if not chunk:
            break
        remain = limit - len(buf)
        buf.extend(chunk[:remain])
    return buf.decode("utf-8", errors="replace")


def _relay_docker_conn(
    local: LocalConn,
    pool: H2ConnectPool,
    device: Device,
    parent_cancel: CancelToken,
) -> None:
    conn_cancel, unlink = CancelToken.link(parent_cancel)
    try:
        try:
            opened = pool.open_connect("docker:80", conn_cancel)
        except Exception as exc:
            local.close()
            if not parent_cancel.cancelled:
                err_line(f"devtools docker: {message_of(exc)}")
                try:
                    device.start_supervisor(parent_cancel)
                except Exception as start_exc:
                    err_line(f"devtools docker: {message_of(start_exc)}")
            return

        stream = opened.stream
        if opened.status != 200:
            body = _read_error_body(stream, 4096, conn_cancel)
            stream.close()
            local.close()
            if not parent_cancel.cancelled:
                err_line(f"devtools docker: 设备拒绝隧道: {opened.status}: {trim_space(body)}")
            return

        def _abort_io() -> None:
            stream.close()
            local.close()

        unreg_abort = conn_cancel.add_callback(_abort_io)
        try:

            def _remote_to_local() -> None:
                try:
                    while not conn_cancel.cancelled:
                        chunk = stream.read(conn_cancel)
                        if not chunk:
                            local.shutdown_write()
                            return
                        local.write(chunk)
                except Exception:
                    conn_cancel.cancel("remote error")

            down_thread = threading.Thread(
                target=_remote_to_local, name="devtools-docker-down", daemon=True
            )
            down_thread.start()

            try:
                while not conn_cancel.cancelled:
                    chunk = local.read(_RELAY_CHUNK_BYTES)
                    if not chunk:
                        stream.end()
                        break
                    if not stream.write(chunk):
                        break
            except Exception:
                conn_cancel.cancel("local error")

            down_thread.join(timeout=5.0)
        finally:
            unreg_abort()
            stream.close()
            local.close()
    finally:
        unlink()


def _configure_docker_context(
    name: str,
    serial: str,
    endpoint: str,
    cancel: CancelToken,
) -> None:
    inspect = exec_file(
        "docker",
        ["context", "inspect", name],
        timeout_ms=10_000,
        cancel=cancel,
        merge_stderr=True,
    )
    action = "update" if inspect.spawn_error == "" and inspect.exit_code == 0 else "create"
    result = exec_file(
        "docker",
        [
            "context",
            action,
            name,
            "--description",
            f"Rosetta on {serial}",
            "--docker",
            f"host={endpoint}",
        ],
        timeout_ms=10_000,
        cancel=cancel,
        merge_stderr=True,
    )
    if result.spawn_error or result.timed_out or result.aborted or result.exit_code != 0:
        if result.spawn_error:
            reason = result.spawn_error
        elif result.aborted:
            reason = "context canceled"
        elif result.timed_out:
            reason = "context deadline exceeded"
        else:
            reason = f"exit status {result.exit_code}"
        detail = trim_space(result.stdout.decode("utf-8", errors="replace"))
        raise DevToolsError(f"docker context {action} {name}: {reason}: {detail}")


def _safe_remove_forward(device: Device, port: int) -> None:
    try:
        device.remove_forward(port)
    except Exception as exc:
        err_line(f"devtools docker: {message_of(exc)}")
