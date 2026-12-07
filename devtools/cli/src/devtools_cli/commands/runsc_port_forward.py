"""runsc port-forward: Unix socket (--stream) and loopback TCP port forwarding."""

from __future__ import annotations

import errno
import os
import re
import selectors
import socket
import threading
from collections.abc import Sequence

from rosetta.runsc import runsc_pb2

from ..adb import Device
from ..flags import FlagSet
from ..io_util import UsageError, err_bytes, err_line, message_of, out_line
from ..net_addr import format_host_port, listen_tcp_socket
from ..platform_util import CancelToken
from ..session import EdgeSession, EdgeSessionOptions
from .runsc_types import ParsedCommand, PortForwardConfig, help_aware

_DIGITS_RE = re.compile(r"^\d+$")


def _parse_port(text: str) -> int:
    if not _DIGITS_RE.match(text):
        return -1
    val = int(text, 10)
    return val if 0 <= val <= 65535 else -1


def parse_port_forward(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc port-forward",
        "runsc port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口",
    )
    unix_path = ""

    def _set_stream(value: str) -> None:
        nonlocal unix_path
        if value == "":
            raise ValueError("本机 Unix socket 路径不能为空")
        unix_path = value

    flags.func("stream", "连接 Mac 上已有的 Unix socket `路径`，仅转发这一条连接", _set_stream)
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if len(pos) != 2 or pos[0] == "":
        raise UsageError(f"runsc port-forward: 需要容器 ID 和端口，收到 [{' '.join(pos)}]")

    spec = pos[1]
    colon = spec.find(":")
    has_local = colon >= 0
    if has_local and unix_path != "":
        raise UsageError("runsc port-forward: --stream 只接受 guest 端口")
    local_text = spec[:colon] if has_local else ""
    remote_text = spec[colon + 1 :] if has_local else spec
    guest = _parse_port(remote_text)
    if guest <= 0:
        raise UsageError(f'runsc port-forward: 无效的 guest 端口 "{remote_text}"')
    local_port = guest
    if has_local:
        local_port = _parse_port(local_text)
        if local_port < 0:
            raise UsageError(f'runsc port-forward: 无效的本机端口 "{local_text}"')

    return ParsedCommand(
        start=runsc_pb2.Start(port_forward=runsc_pb2.PortForward(container_id=pos[0], port=guest)),
        port_forward=PortForwardConfig(unix_path=unix_path, local_port=local_port),
    )


class _SocketInput:
    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock

    def read(self, size: int) -> bytes:
        try:
            return self._sock.recv(size)
        except OSError:
            return b""


def _connect_unix(path: str, timeout_sec: float, cancel: CancelToken) -> socket.socket:
    if cancel.cancelled:
        raise RuntimeError("connect aborted")
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout_sec)

    def _on_cancel() -> None:
        try:
            sock.close()
        except OSError:
            pass

    unreg = cancel.add_callback(_on_cancel)
    try:
        sock.connect(path)
        sock.settimeout(None)
        return sock
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        raise
    finally:
        unreg()


def run_port_forward(
    start: runsc_pb2.Start,
    config: PortForwardConfig,
    serial: str,
    cancel: CancelToken,
) -> int:
    device = Device(serial)
    try:
        device.resolve(cancel)
    except Exception as exc:
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    if config.unix_path:
        try:
            sock = _connect_unix(config.unix_path, 10.0, cancel)
        except Exception as exc:
            err_line(f"runsc port-forward: {message_of(exc)}")
            return 1
        return _relay_socket(start, device.serial, sock, cancel)

    try:
        server_sock, bound_host, bound_port = listen_tcp_socket(
            "127.0.0.1", config.local_port, backlog=64
        )
    except Exception as exc:
        err_line(f"runsc port-forward: {message_of(exc)}")
        return 1

    if start.WhichOneof("command") != "port_forward":
        server_sock.close()
        return 1
    pf = start.port_forward
    out_line(
        f'转发 {format_host_port(bound_host, bound_port)} 到容器 "{pf.container_id}" 的 '
        f"127.0.0.1:{pf.port}"
    )

    lifetime, unlink = CancelToken.link(cancel)
    wake_r, wake_w = os.pipe()
    os.set_blocking(wake_r, False)
    os.set_blocking(wake_w, False)
    active_lock = threading.Lock()
    active_sockets: set[socket.socket] = set()
    active_threads: set[threading.Thread] = set()

    def _wake_accept() -> None:
        try:
            os.write(wake_w, b"\x01")
        except OSError:
            pass

    unreg_wake = lifetime.add_callback(_wake_accept)

    def _accept_loop() -> None:
        sel = selectors.PollSelector()
        try:
            sel.register(wake_r, selectors.EVENT_READ, "wake")
            sel.register(server_sock, selectors.EVENT_READ, "listen")
            while not lifetime.cancelled:
                try:
                    ready = sel.select()
                except InterruptedError:
                    continue
                for key, _ in ready:
                    if key.data == "wake":
                        return
                    while not lifetime.cancelled:
                        try:
                            conn, _ = server_sock.accept()
                        except BlockingIOError:
                            break
                        except OSError as exc:
                            if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                                break
                            return
                        conn.setblocking(True)

                        def _worker(c: socket.socket) -> None:
                            try:
                                _relay_socket(start, device.serial, c, lifetime)
                            finally:
                                with active_lock:
                                    active_sockets.discard(c)
                                    active_threads.discard(threading.current_thread())

                        t = threading.Thread(
                            target=_worker, args=(conn,), name="devtools-pf-relay", daemon=True
                        )
                        with active_lock:
                            if lifetime.is_cancelled():
                                conn.close()
                                return
                            active_sockets.add(conn)
                            active_threads.add(t)
                        t.start()
        finally:
            try:
                sel.close()
            except Exception:
                pass

    accept_thread = threading.Thread(target=_accept_loop, name="devtools-pf-accept", daemon=True)
    accept_thread.start()

    wait_start = runsc_pb2.Start(wait=runsc_pb2.ContainerRef(container_id=pf.container_id))
    wait_session = EdgeSession(
        EdgeSessionOptions(
            start=wait_start,
            serial=device.serial,
            input_source=None,
            write_stdout=lambda _: None,
            write_stderr=err_bytes,
        )
    )

    try:
        wait_code = wait_session.run(lifetime)
    finally:
        lifetime.cancel("port-forward finished")
        unreg_wake()
        unlink()
        accept_thread.join(timeout=2.0)
        try:
            server_sock.close()
        except OSError:
            pass
        for fd in (wake_w, wake_r):
            try:
                os.close(fd)
            except OSError:
                pass
        with active_lock:
            socks_snap = list(active_sockets)
            threads_snap = list(active_threads)
        for sock in socks_snap:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        for t in threads_snap:
            t.join(timeout=2.0)

    return 0 if cancel.cancelled else wait_code


def _relay_socket(
    start: runsc_pb2.Start,
    serial: str,
    sock: socket.socket,
    parent_cancel: CancelToken,
) -> int:
    combined, unlink = CancelToken.link(parent_cancel)

    def _close_sock() -> None:
        try:
            sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            sock.close()
        except OSError:
            pass

    unreg = combined.add_callback(_close_sock)

    def _write_stdout(data: bytes) -> None:
        sock.sendall(data)

    def _close_stdout() -> bool:
        try:
            sock.shutdown(socket.SHUT_WR)
        except OSError:
            pass
        return True

    session = EdgeSession(
        EdgeSessionOptions(
            start=start,
            serial=serial,
            input_source=_SocketInput(sock),
            write_stdout=_write_stdout,
            write_stderr=err_bytes,
            close_stdout=_close_stdout,
        )
    )
    try:
        return session.run(combined)
    finally:
        combined.cancel("relay done")
        unreg()
        unlink()
        _close_sock()
