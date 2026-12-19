"""Exact Decimal-based Go time.ParseDuration parsing and formatting."""

from __future__ import annotations

import math
import re
from decimal import Decimal

_GO_DURATION_SYNTAX = re.compile(
    r"^[+-]?(?:0|(?:(?:\d+(?:\.\d+)?|\.\d+)(?:ns|us|µs|μs|ms|s|m|h))+)$"
)
_GO_DURATION_PART = re.compile(r"(\d+(?:\.\d+)?|\.\d+)(ns|us|µs|μs|ms|s|m|h)")

_NS_PER_US = 1_000
_NS_PER_MS = 1_000_000
_NS_PER_SEC = 1_000_000_000

_UNIT_NANOS: dict[str, int] = {
    "ns": 1,
    "us": _NS_PER_US,
    "µs": _NS_PER_US,
    "μs": _NS_PER_US,
    "ms": _NS_PER_MS,
    "s": _NS_PER_SEC,
    "m": 60 * _NS_PER_SEC,
    "h": 3_600 * _NS_PER_SEC,
}


def parse_go_duration_nanos(raw: str) -> int:
    """Strictly parse Go time.ParseDuration syntax into integer nanoseconds."""
    if not _GO_DURATION_SYNTAX.match(raw):
        raise ValueError(f'invalid duration "{raw}"')
    if raw in ("0", "+0", "-0"):
        return 0
    neg = raw.startswith("-")
    body = raw[1:] if raw[0] in "+-" else raw
    total = Decimal(0)
    for num_str, unit in _GO_DURATION_PART.findall(body):
        total += Decimal(num_str) * _UNIT_NANOS[unit]
    nanos = int(round(total))
    return -nanos if neg else nanos


def parse_go_duration_seconds(raw: str, *, allow_bare_seconds: bool = False) -> float:
    """Parse Go duration syntax (and optionally bare finite seconds) into float seconds."""
    text = raw.strip()
    if not text:
        if allow_bare_seconds:
            return 0.0
        raise ValueError(f'invalid duration "{raw}"')
    if allow_bare_seconds:
        try:
            val = float(text)
        except ValueError:
            pass
        else:
            if math.isfinite(val):
                return val
            raise ValueError(f'invalid duration "{raw}"')
    return float(Decimal(parse_go_duration_nanos(text)) / _NS_PER_SEC)


def format_go_duration(seconds: float) -> str:
    """Format a positive duration in seconds as an exact Go time.ParseDuration string."""
    if not math.isfinite(seconds) or seconds <= 0:
        return "0s"
    nanos = int((Decimal(str(seconds)) * _NS_PER_SEC).to_integral_value())
    if nanos == 0:
        return "0s"
    if nanos % _NS_PER_SEC == 0:
        return f"{nanos // _NS_PER_SEC}s"
    if nanos % _NS_PER_MS == 0:
        return f"{nanos // _NS_PER_MS}ms"
    if nanos % _NS_PER_US == 0:
        return f"{nanos // _NS_PER_US}us"
    return f"{nanos}ns"
