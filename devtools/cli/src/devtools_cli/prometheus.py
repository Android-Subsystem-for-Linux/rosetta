"""Prometheus text exposition parser, cross-container merger, and sorted formatter."""

from __future__ import annotations

import re
from dataclasses import dataclass, field

_EXPORTER_PREFIX_RE = re.compile(r"^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$")
_PROM_FLOAT_RE = re.compile(
    r"^[+-]?(?:(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?|[iI][nN][fF]|[nN][aA][nN])$"
)
_PROM_INT_RE = re.compile(r"^[+-]?\d+$")
_HISTOGRAM_SUFFIXES = ("_bucket", "_count", "_sum")


@dataclass
class MetricFamily:
    name: str
    help: str = ""
    type: str = ""
    sample_lines: list[str] = field(default_factory=list)


MetricFamilyMap = dict[str, MetricFamily]


def is_valid_exporter_prefix(prefix: str) -> bool:
    return _EXPORTER_PREFIX_RE.match(prefix) is not None


def _trim_line(line: str) -> str:
    return line.lstrip(" \t").rstrip(" \t\r")


def _is_metric_first_char(ch: str) -> bool:
    return ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ch in ("_", ":")


def _is_metric_rest_char(ch: str) -> bool:
    return _is_metric_first_char(ch) or ("0" <= ch <= "9")


def _validate_sample_line(line: str) -> bool:
    if not line or not _is_metric_first_char(line[0]):
        return False
    i = 1
    n = len(line)
    while i < n and _is_metric_rest_char(line[i]):
        i += 1
    if i < n and line[i] == "{":
        i += 1
        in_quotes = False
        escaped = False
        closed = False
        while i < n:
            c = line[i]
            i += 1
            if in_quotes:
                if escaped:
                    escaped = False
                elif c == "\\":
                    escaped = True
                elif c == '"':
                    in_quotes = False
            elif c == '"':
                in_quotes = True
            elif c == "}":
                closed = True
                break
        if in_quotes or not closed:
            return False
    if i >= n or line[i] not in (" ", "\t"):
        return False
    rest = line[i:].strip()
    if not rest:
        return False
    fields = re.split(r"[ \t]+", rest)
    if len(fields) > 2 or not _PROM_FLOAT_RE.match(fields[0]):
        return False
    if len(fields) == 2 and not _PROM_INT_RE.match(fields[1]):
        return False
    return True


def _extract_sample_family(line: str, families: MetricFamilyMap) -> str:
    end = 0
    n = len(line)
    while end < n and line[end] not in ("{", " ", "\t"):
        end += 1
    raw = line[:end]
    if raw in families:
        return raw
    for suffix in _HISTOGRAM_SUFFIXES:
        if len(raw) > len(suffix) and raw.endswith(suffix):
            base = raw[: -len(suffix)]
            fam = families.get(base)
            if fam is not None and fam.type in ("histogram", "summary"):
                return base
    return raw


def _get_or_create(families: MetricFamilyMap, name: str) -> MetricFamily:
    fam = families.get(name)
    if fam is None:
        fam = MetricFamily(name=name)
        families[name] = fam
    return fam


def parse_prometheus_text(text: str) -> MetricFamilyMap:
    families: MetricFamilyMap = {}
    for idx, raw_line in enumerate(text.split("\n")):
        line_no = idx + 1
        line = _trim_line(raw_line)
        if not line:
            continue
        if line.startswith("#"):
            rest = _trim_line(line[1:])
            if rest.startswith("HELP") and (len(rest) == 4 or rest[4] in (" ", "\t")):
                body = _trim_line(rest[4:])
                m = re.search(r"[ \t]", body)
                if m is None:
                    raise ValueError(f"line {line_no}: malformed HELP")
                name = body[: m.start()]
                help_text = _trim_line(body[m.start() + 1 :])
                _get_or_create(families, name).help = help_text
            elif rest.startswith("TYPE") and (len(rest) == 4 or rest[4] in (" ", "\t")):
                body = _trim_line(rest[4:])
                m = re.search(r"[ \t]", body)
                if m is None:
                    raise ValueError(f"line {line_no}: malformed TYPE")
                name = body[: m.start()]
                metric_type = _trim_line(body[m.start() + 1 :])
                _get_or_create(families, name).type = metric_type
            continue

        if not _validate_sample_line(line):
            raise ValueError(f"line {line_no}: invalid metric sample: {line}")
        fam_name = _extract_sample_family(line, families)
        _get_or_create(families, fam_name).sample_lines.append(line)
    return families


def merge_metric_families(target: MetricFamilyMap, snapshot: MetricFamilyMap) -> None:
    for name, incoming in snapshot.items():
        existing = target.get(name)
        if existing is not None:
            if existing.type != incoming.type or existing.help != incoming.help:
                raise ValueError(f'指标 "{name}" 在不同容器中的定义不一致')
            existing.sample_lines.extend(incoming.sample_lines)
        else:
            target[name] = MetricFamily(
                name=incoming.name,
                help=incoming.help,
                type=incoming.type,
                sample_lines=list(incoming.sample_lines),
            )


def format_prometheus_text(families: MetricFamilyMap) -> str:
    lines: list[str] = []
    for name in sorted(families.keys()):
        fam = families[name]
        if fam.help != "":
            lines.append(f"# HELP {name} {fam.help}")
        if fam.type != "":
            lines.append(f"# TYPE {name} {fam.type}")
        lines.extend(fam.sample_lines)
    return "" if not lines else "\n".join(lines) + "\n"
