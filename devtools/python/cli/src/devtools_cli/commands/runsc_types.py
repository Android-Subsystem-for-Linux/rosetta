"""Shared dataclasses and validation helpers for Click-based runsc command parsers."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass

from asl.devtools import edge_pb2

from ..io_util import UsageError
from ..metrics import MetricServerConfig


@dataclass(frozen=True)
class PortForwardConfig:
    unix_path: str
    local_port: int


@dataclass
class ParsedCommand:
    start: edge_pb2.Start | None = None
    retained_id: str | None = None
    stdout_path: str | None = None
    local: Callable[[], None] | None = None
    metric_server: MetricServerConfig | None = None
    port_forward: PortForwardConfig | None = None


@dataclass
class ParseContext:
    network: str = ""
    network_bind: str = ""
    serial: str = ""


def require_container_id(cmd: str, pos: Sequence[str]) -> str:
    if len(pos) != 1 or pos[0] == "":
        raise UsageError(f"runsc {cmd}: 需要一个容器 ID，收到 [{' '.join(pos)}]")
    return pos[0]


def strip_single_dashdash(args: Sequence[str]) -> list[str]:
    items = list(args)
    if items and items[0] == "--":
        return items[1:]
    return items
