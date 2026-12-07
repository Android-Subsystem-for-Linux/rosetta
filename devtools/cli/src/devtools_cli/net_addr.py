"""IP literal validation, host:port formatting, and POSIX socket listener helpers."""

from __future__ import annotations

import os
import re
import socket
import stat

_IPV4_PART_RE = re.compile(r"^(?:0|[1-9]\d*)$")
_IPV6_HEX_RE = re.compile(r"^[0-9a-fA-F]{1,4}$")


def _parse_ipv4(host: str) -> list[int] | None:
    parts = host.split(".")
    if len(parts) != 4:
        return None
    out: list[int] = []
    for part in parts:
        if not _IPV4_PART_RE.match(part):
            return None
        val = int(part, 10)
        if val < 0 or val > 255:
            return None
        out.append(val)
    return out


def _parse_ipv6_part(text: str) -> list[int] | None:
    if text == "":
        return []
    groups = text.split(":")
    nums: list[int] = []
    for idx, seg in enumerate(groups):
        if idx == len(groups) - 1 and "." in seg:
            v4 = _parse_ipv4(seg)
            if v4 is None:
                return None
            nums.append((v4[0] << 8) | v4[1])
            nums.append((v4[2] << 8) | v4[3])
            continue
        if not _IPV6_HEX_RE.match(seg):
            return None
        nums.append(int(seg, 16))
    return nums


def _parse_ipv6(host: str) -> list[int] | None:
    if ":" not in host:
        return None
    halves = host.split("::")
    if len(halves) > 2:
        return None
    left = _parse_ipv6_part(halves[0])
    if left is None:
        return None
    if len(halves) == 1:
        return left if len(left) == 8 else None
    right = _parse_ipv6_part(halves[1])
    if right is None:
        return None
    missing = 8 - len(left) - len(right)
    if missing < 1:
        return None
    return [*left, *([0] * missing), *right]


def is_ip(host: str) -> int:
    if _parse_ipv4(host) is not None:
        return 4
    if _parse_ipv6(host) is not None:
        return 6
    return 0


def is_loopback_ip(host: str) -> bool:
    """Check whether literal IP is 127.0.0.0/8 or ::1; rejects hostnames."""
    v4 = _parse_ipv4(host)
    if v4 is not None:
        return v4[0] == 127
    v6 = _parse_ipv6(host)
    if v6 is not None:
        return all(x == 0 for x in v6[:7]) and v6[7] == 1
    return False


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
        os.unlink(target)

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
