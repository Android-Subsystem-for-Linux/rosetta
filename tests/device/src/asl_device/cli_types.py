"""Reusable Click parameter types for duration, NAME=VALUE env pairs, and CSV choice lists."""

from __future__ import annotations

from collections.abc import Sequence
from typing import Any, override

import click

from devtools_common.duration import parse_go_duration_seconds


class DurationSeconds(click.ParamType[float]):
    """Parse non-negative Go duration syntax or bare finite seconds into float seconds."""

    name = "duration"

    @override
    def convert(
        self,
        value: Any,
        param: click.Parameter | None,
        ctx: click.Context | None,
    ) -> float:
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            seconds = float(value)
        else:
            try:
                seconds = parse_go_duration_seconds(str(value), allow_bare_seconds=True)
            except ValueError as exc:
                self.fail(str(exc), param, ctx)
        if seconds < 0:
            self.fail(f"duration must be non-negative, got {value!r}", param, ctx)
        return seconds


class EnvPair(click.ParamType[str]):
    """Validate one NAME=VALUE environment variable entry."""

    name = "NAME=VALUE"

    @override
    def convert(
        self,
        value: Any,
        param: click.Parameter | None,
        ctx: click.Context | None,
    ) -> str:
        item = str(value)
        if "=" not in item or item.startswith("="):
            self.fail(f"{item!r} is not NAME=VALUE", param, ctx)
        return item


class CsvChoice(click.ParamType[list[str]]):
    """Comma-separated choice list preserving input order and deduplicating entries."""

    name = "csv"

    def __init__(
        self,
        allowed: Sequence[str],
        *,
        label: str = "value",
        allow_all: bool = False,
    ) -> None:
        self.allowed = tuple(allowed)
        self.label = label
        self.allow_all = allow_all

    def parse(self, raw: str) -> list[str]:
        trimmed = raw.strip()
        if self.allow_all and (not trimmed or trimmed == "all"):
            return list(self.allowed)
        out: list[str] = []
        seen: set[str] = set()
        for item in trimmed.split(","):
            val = item.strip()
            if not val:
                continue
            if val not in self.allowed:
                raise ValueError(
                    f"unknown {self.label} {val!r} (allowed: {', '.join(self.allowed)})"
                )
            if val not in seen:
                seen.add(val)
                out.append(val)
        if not out:
            raise ValueError(f"must specify at least one {self.label}")
        return out

    @override
    def convert(
        self,
        value: Any,
        param: click.Parameter | None,
        ctx: click.Context | None,
    ) -> list[str]:
        if isinstance(value, (list, tuple)):
            return [str(v) for v in value]
        try:
            return self.parse(str(value))
        except ValueError as exc:
            self.fail(str(exc), param, ctx)
