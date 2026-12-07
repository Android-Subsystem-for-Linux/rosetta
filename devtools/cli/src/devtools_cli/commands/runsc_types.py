"""Shared parsed-command types and helpers for runsc subcommands."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import TypeVar

from rosetta.runsc import runsc_pb2

from ..flags import FlagSet, HelpSignal
from ..io_util import UsageError, out
from ..metrics import MetricServerConfig

T = TypeVar("T")


@dataclass(frozen=True)
class ParseContext:
    network: str
    serial: str


@dataclass(frozen=True)
class PortForwardConfig:
    unix_path: str
    local_port: int


@dataclass
class ParsedCommand:
    start: runsc_pb2.Start | None = None
    local: Callable[[], None] | None = None
    retained_id: str | None = None
    stdout_path: str | None = None
    port_forward: PortForwardConfig | None = None
    metric_server: MetricServerConfig | None = None


def help_aware(flags: FlagSet, action: Callable[[], T]) -> T | None:
    try:
        return action()
    except HelpSignal:
        out(flags.usage_text())
        return None


def require_container_id(cmd: str, pos: Sequence[str]) -> str:
    if len(pos) != 1 or pos[0] == "":
        raise UsageError(f"runsc {cmd}: 需要一个容器 ID，收到 [{' '.join(pos)}]")
    return pos[0]
