"""IP literal validation, host:port formatting, and POSIX socket listener helpers."""

from __future__ import annotations

import asyncio
import errno
import ipaddress
import os
import socket
import stat
from typing import Protocol


def _parse_ip(host: str) -> ipaddress.IPv4Address | ipaddress.IPv6Address | None:
    if "%" in host:
        return None
    try:
        return ipaddress.ip_address(host)
    except ValueError:
        return None


def is_ip(host: str) -> int:
    addr = _parse_ip(host)
    return addr.version if addr is not None else 0


def is_loopback_ip(host: str) -> bool:
    """Check whether literal IP is 127.0.0.0/8 or ::1; rejects hostnames."""
    addr = _parse_ip(host)
    return addr is not None and addr.is_loopback


def parse_port(text: str, *, allow_zero: bool = False) -> int | None:
    """Parse an ASCII base-10 port in [1, 65535] (or [0, 65535] when allow_zero=True)."""
    if not text.isascii() or not text.isdigit():
        return None
    port = int(text, 10)
    min_port = 0 if allow_zero else 1
    return port if min_port <= port <= 65535 else None


def split_host_port(address: str) -> tuple[str, str] | None:
    if address.startswith("["):
        end = address.find("]")
        if end < 0 or end + 1 >= len(address) or address[end + 1] != ":":
            return None
        return address[1:end], address[end + 2 :]
    first = address.find(":")
    last = address.rfind(":")
    if first < 0 or first != last:
        return None
    return address[:first], address[first + 1 :]


def format_host_port(host: str, port: int) -> str:
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"


def listen_tcp_socket(host: str, port: int, backlog: int = 128) -> tuple[socket.socket, str, int]:
    family = socket.AF_INET6 if ":" in host else socket.AF_INET
    sock = socket.socket(family, socket.SOCK_STREAM)
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind((host, port))
        sock.listen(backlog)
        sock.setblocking(False)
        bound = sock.getsockname()
        return sock, str(bound[0]), int(bound[1])
    except Exception:
        sock.close()
        raise


def listen_unix_socket(target: str, backlog: int = 128) -> socket.socket:
    """Bind Unix domain socket: 0700 parent dir, stale socket cleanup, never delete regular files."""
    parent = os.path.dirname(target)
    if parent not in ("", "."):
        os.makedirs(parent, mode=0o700, exist_ok=True)
        try:
            os.chmod(parent, 0o700)
        except OSError:
            pass
    try:
        st = os.lstat(target)
    except FileNotFoundError:
        st = None
    if st is not None and stat.S_ISSOCK(st.st_mode):
        probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            probe.setblocking(False)
            probe.connect(target)
        except OSError as exc:
            if exc.errno in (errno.ECONNREFUSED, errno.ENOENT):
                os.unlink(target)
            elif exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EINPROGRESS):
                raise OSError(errno.EADDRINUSE, f"Unix socket already in use: {target}") from exc
            else:
                raise
        else:
            raise OSError(errno.EADDRINUSE, f"Unix socket already in use: {target}")
        finally:
            probe.close()

    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.bind(target)
        try:
            os.chmod(target, 0o600)
        except OSError:
            pass
        sock.listen(backlog)
        sock.setblocking(False)
        return sock
    except Exception:
        sock.close()
        raise


def remove_unix_socket(target: str) -> None:
    try:
        st = os.lstat(target)
        if stat.S_ISSOCK(st.st_mode):
            os.unlink(target)
    except OSError:
        pass


class _ClosableServer(Protocol):
    def close(self) -> None: ...
    async def wait_closed(self) -> None: ...


async def close_server(
    server: _ClosableServer,
    *,
    timeout: float = 0.5,
    raw_server: object | None = None,
    wait_after_close_clients: float = 0.0,
) -> None:
    """Close an asyncio or grpclib server with bounded wait and client-close fallback."""
    server.close()
    try:
        await asyncio.wait_for(server.wait_closed(), timeout=timeout)
        return
    except TimeoutError:
        pass
    target = server if raw_server is None else raw_server
    if target is None:
        return
    close_clients = getattr(target, "close_clients", None)
    if callable(close_clients):
        close_clients()
    if wait_after_close_clients > 0:
        try:
            await asyncio.wait_for(server.wait_closed(), timeout=wait_after_close_clients)
        except TimeoutError:
            abort_clients = getattr(target, "abort_clients", None)
            if callable(abort_clients):
                abort_clients()
