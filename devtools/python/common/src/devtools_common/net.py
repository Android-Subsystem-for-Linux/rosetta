"""Network address and TCP port parsing utilities."""

from __future__ import annotations


def parse_port(text: str, *, allow_zero: bool = False) -> int | None:
    """Parse an ASCII base-10 TCP port in [1, 65535] (or [0, 65535] when allow_zero=True)."""
    if not text.isascii() or not text.isdigit():
        return None
    port = int(text, 10)
    min_port = 0 if allow_zero else 1
    return port if min_port <= port <= 65535 else None
