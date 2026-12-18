"""Error types and standard stream I/O helpers."""

from __future__ import annotations

import sys

from devtools_common.subprocess_util import trim_space as trim_space


class UsageError(Exception):
    """CLI argument or input validation error (exit code 2)."""


class DevToolsError(Exception):
    """Runtime failure (exit code 1)."""


def out(text: str) -> None:
    out_bytes(text.encode("utf-8"))


def err(text: str) -> None:
    err_bytes(text.encode("utf-8"))


def out_line(text: str = "") -> None:
    out_bytes((text + "\n").encode("utf-8"))


def err_line(text: str = "") -> None:
    err_bytes((text + "\n").encode("utf-8"))


def out_bytes(data: bytes) -> None:
    if not data:
        return
    buf = sys.stdout.buffer
    buf.write(data)
    buf.flush()


def err_bytes(data: bytes) -> None:
    if not data:
        return
    buf = sys.stderr.buffer
    buf.write(data)
    buf.flush()


def message_of(error: BaseException) -> str:
    msg = str(error)
    return msg if msg else error.__class__.__name__
