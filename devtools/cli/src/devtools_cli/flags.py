"""Go flag.FlagSet-compatible CLI option parser."""

from __future__ import annotations

import builtins
import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from typing import Literal

from .io_util import UsageError

_INT_RE = re.compile(r"^[+-]?\d+$")
_INT64_MIN = -(1 << 63)
_INT64_MAX = (1 << 63) - 1

OptionKind = Literal["bool", "string", "int", "variadic", "func"]


class HelpSignal(Exception):
    """Raised when -h, -help, or --help is requested (exit code 0)."""


@dataclass
class _Option:
    name: str
    kind: OptionKind
    description: str
    default_display: str
    value: bool | str | int
    values: list[str] = field(default_factory=list)
    on_value: Callable[[str], None] | None = None


class FlagSet:
    """Go-flag compatible parser stopping at '--' or the first positional argument."""

    def __init__(self, name: str, usage: str) -> None:
        self._name = name
        self._usage = usage
        self._options: list[_Option] = []

    def bool(self, name: str, fallback: bool, description: str) -> None:
        self._options.append(
            _Option(
                name=name,
                kind="bool",
                description=description,
                default_display="true" if fallback else "",
                value=fallback,
            )
        )

    def string(self, name: str, fallback: str, description: str) -> None:
        self._options.append(
            _Option(
                name=name,
                kind="string",
                description=description,
                default_display=f' (default "{fallback}")' if fallback != "" else "",
                value=fallback,
            )
        )

    def int(self, name: str, fallback: int, description: str) -> None:
        self._options.append(
            _Option(
                name=name,
                kind="int",
                description=description,
                default_display=f" (default {fallback})" if fallback != 0 else "",
                value=fallback,
            )
        )

    def variadic(self, name: str, description: str) -> None:
        self._options.append(
            _Option(
                name=name,
                kind="variadic",
                description=description,
                default_display="",
                value="",
            )
        )

    def func(self, name: str, description: str, handler: Callable[[str], None]) -> None:
        self._options.append(
            _Option(
                name=name,
                kind="func",
                description=description,
                default_display="",
                value="",
                on_value=handler,
            )
        )

    def get_string(self, name: str) -> str:
        return str(self._require_option(name).value)

    def get_bool(self, name: str) -> builtins.bool:
        return self._require_option(name).value is True

    def get_int(self, name: str) -> builtins.int:
        val = self._require_option(name).value
        if isinstance(val, builtins.bool) or not isinstance(val, builtins.int):
            raise RuntimeError(f"option {name} is not an int")
        return val

    def get_all(self, name: str) -> list[str]:
        opt = self._require_option(name)
        if opt.kind != "variadic":
            raise RuntimeError(f"option {name} is not variadic")
        return list(opt.values)

    def options_text(self) -> str:
        lines: list[str] = []
        for opt in self._options:
            placeholder, text = _unquote_usage(opt)
            lines.append(f"  -{opt.name}{placeholder}")
            lines.append(f"    \t{text}{opt.default_display}")
        return "" if not lines else "\n".join(lines) + "\n"

    def usage_text(self) -> str:
        opts = self.options_text()
        if opts == "":
            return f"用法: {self._usage}\n"
        return f"用法: {self._usage}\n{opts}"

    def parse(self, args: Sequence[str]) -> list[str]:
        index = 0
        total = len(args)
        while index < total:
            token = args[index]
            if token == "--":
                return list(args[index + 1 :])
            if len(token) < 2 or not token.startswith("-"):
                return list(args[index:])
            body = token[1:]
            if body.startswith("-"):
                body = body[1:]
            if body == "" or body.startswith("-") or body.startswith("="):
                raise UsageError(f"{self._name}: bad flag syntax: {token}")
            if body in ("h", "help"):
                raise HelpSignal()

            eq = body.find("=")
            flag_name = body if eq < 0 else body[:eq]
            inline_value: str | None = None if eq < 0 else body[eq + 1 :]
            opt = self._find(flag_name)
            if opt is None:
                raise UsageError(f"{self._name}: flag provided but not defined: -{flag_name}")

            if opt.kind == "bool":
                if inline_value is None:
                    opt.value = True
                else:
                    parsed_bool = _parse_bool(inline_value)
                    if parsed_bool is None:
                        raise UsageError(
                            f'{self._name}: invalid boolean value "{inline_value}" '
                            f"for -{flag_name}: parse error"
                        )
                    opt.value = parsed_bool
                index += 1
                continue

            if inline_value is not None:
                raw = inline_value
                index += 1
            else:
                if index + 1 >= total:
                    raise UsageError(f"{self._name}: flag needs an argument: -{flag_name}")
                raw = args[index + 1]
                index += 2

            self._assign_value(opt, flag_name, raw)

        return []

    def _assign_value(self, opt: _Option, flag_name: str, raw: str) -> None:
        if opt.kind == "int":
            if not _INT_RE.match(raw):
                raise UsageError(
                    f'{self._name}: invalid value "{raw}" for flag -{flag_name}: parse error'
                )
            parsed = int(raw, 10)
            if parsed < _INT64_MIN or parsed > _INT64_MAX:
                raise UsageError(
                    f'{self._name}: invalid value "{raw}" for flag -{flag_name}: value out of range'
                )
            opt.value = parsed
        elif opt.kind == "variadic":
            opt.value = raw
            opt.values.append(raw)
        elif opt.kind == "func":
            opt.value = raw
            if opt.on_value is not None:
                try:
                    opt.on_value(raw)
                except Exception as exc:
                    raise UsageError(
                        f'{self._name}: invalid value "{raw}" for flag -{flag_name}: {exc}'
                    ) from exc
        else:
            opt.value = raw

    def _find(self, name: str) -> _Option | None:
        for opt in self._options:
            if opt.name == name:
                return opt
        return None

    def _require_option(self, name: str) -> _Option:
        opt = self._find(name)
        if opt is None:
            raise RuntimeError(f"unknown option {name}")
        return opt


def _unquote_usage(opt: _Option) -> tuple[str, str]:
    raw = opt.description
    start = raw.find("`")
    if start >= 0:
        end = raw.find("`", start + 1)
        if end > start + 1:
            placeholder_name = raw[start + 1 : end]
            text = raw[:start] + placeholder_name + raw[end + 1 :]
            return ("" if opt.kind == "bool" else f" {placeholder_name}", text)
    return ("" if opt.kind == "bool" else " <值>", raw)


def _parse_bool(raw: str) -> bool | None:
    if raw in ("1", "t", "T", "true", "TRUE", "True"):
        return True
    if raw in ("0", "f", "F", "false", "FALSE", "False"):
        return False
    return None
