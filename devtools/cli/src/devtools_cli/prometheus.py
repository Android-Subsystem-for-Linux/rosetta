"""Prometheus text exposition parser (via prometheus-client), merger, and sorted formatter."""

from __future__ import annotations

import math
import re
from dataclasses import dataclass, field

from prometheus_client.metrics_core import Metric
from prometheus_client.parser import text_string_to_metric_families
from prometheus_client.samples import Sample, Timestamp

_EXPORTER_PREFIX_RE = re.compile(r"^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$")
_TYPE_HEADER_RE = re.compile(r"^[ \t]*#[ \t]*TYPE[ \t]+([^\s]+)[ \t]+([^\s]+)[ \t]*$")
_HELP_HEADER_RE = re.compile(r"^[ \t]*#[ \t]*HELP[ \t]+([^\s]+)(?:[ \t]+(.*))?$")


@dataclass
class MetricFamily:
    name: str
    help: str = ""
    type: str = ""
    samples: list[Sample] = field(default_factory=list)


MetricFamilyMap = dict[str, MetricFamily]


def is_valid_exporter_prefix(prefix: str) -> bool:
    return _EXPORTER_PREFIX_RE.match(prefix) is not None


def _escape_help(text: str) -> str:
    return text.replace("\\", "\\\\").replace("\n", "\\n")


def _escape_label_value(text: str) -> str:
    return text.replace("\\", "\\\\").replace("\n", "\\n").replace('"', '\\"')


def _format_float(value: float | int) -> str:
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value)
    fval = float(value)
    if math.isnan(fval):
        return "NaN"
    if math.isinf(fval):
        return "+Inf" if fval > 0 else "-Inf"
    if fval.is_integer() and abs(fval) < 1e15:
        return str(int(fval))
    return repr(fval)


def _format_timestamp(ts: float | Timestamp | None) -> str:
    if ts is None:
        return ""
    if isinstance(ts, Timestamp):
        ms = ts.sec * 1000 + ts.nsec // 1_000_000
        return f" {ms}"
    return f" {int(round(ts * 1000.0))}"


def _format_sample(sample: Sample) -> str:
    if sample.labels:
        pairs = ",".join(
            f'{k}="{_escape_label_value(v)}"' for k, v in sample.labels.items()
        )
        prefix = f"{sample.name}{{{pairs}}}"
    else:
        prefix = sample.name
    return f"{prefix} {_format_float(sample.value)}{_format_timestamp(sample.timestamp)}"


def _scan_raw_headers(text: str) -> tuple[dict[str, str], dict[str, str]]:
    """Collect original Prometheus 0.0.4 TYPE/HELP names and detect malformed comment headers."""
    raw_types: dict[str, str] = {}
    raw_helps: dict[str, str] = {}
    for idx, raw_line in enumerate(text.splitlines(), start=1):
        stripped = raw_line.strip()
        if not stripped.startswith("#"):
            continue
        rest = stripped[1:].lstrip(" \t")
        if rest.startswith("HELP") and (len(rest) == 4 or rest[4] in (" ", "\t")):
            m = _HELP_HEADER_RE.match(raw_line)
            if m is None or m.group(2) is None:
                raise ValueError(f"line {idx}: malformed HELP")
            raw_helps[m.group(1)] = m.group(2).strip()
        elif rest.startswith("TYPE") and (len(rest) == 4 or rest[4] in (" ", "\t")):
            m = _TYPE_HEADER_RE.match(raw_line)
            if m is None:
                raise ValueError(f"line {idx}: malformed TYPE")
            raw_types[m.group(1)] = m.group(2).strip()
    return raw_types, raw_helps


def _restore_family(
    parsed: Metric,
    raw_types: dict[str, str],
    raw_helps: dict[str, str],
    sandbox: str | None,
) -> MetricFamily:
    # prometheus_client normalizes Prometheus 0.0.4 counter names by stripping/adding `_total`
    # and maps `untyped` -> `unknown`. Preserve the exact upstream Prometheus 0.0.4 names.
    name = parsed.name
    typ = parsed.type
    strip_counter_total = False

    if typ == "counter":
        if f"{name}_total" in raw_types or f"{name}_total" in raw_helps:
            name = f"{name}_total"
        elif name in raw_types or name in raw_helps:
            strip_counter_total = True
    elif typ == "unknown":
        if raw_types.get(name) == "untyped":
            typ = "untyped"
        elif name not in raw_types:
            typ = ""

    help_text = raw_helps.get(name, _escape_help(parsed.documentation))
    samples: list[Sample] = []
    for s in parsed.samples:
        s_name = s.name
        if strip_counter_total and s_name == f"{name}_total":
            s_name = name
        labels = dict(s.labels)
        if sandbox is not None and "sandbox" not in labels:
            labels["sandbox"] = sandbox
        samples.append(
            Sample(
                name=s_name,
                labels=labels,
                value=s.value,
                timestamp=s.timestamp,
                exemplar=s.exemplar,
                native_histogram=s.native_histogram,
            )
        )
    return MetricFamily(name=name, help=help_text, type=typ, samples=samples)


def parse_prometheus_text(text: str, *, sandbox: str | None = None) -> MetricFamilyMap:
    """Parse Prometheus text exposition via prometheus_client and preserve family definitions."""
    raw_types, raw_helps = _scan_raw_headers(text)
    families: MetricFamilyMap = {}
    for parsed in text_string_to_metric_families(text):
        fam = _restore_family(parsed, raw_types, raw_helps, sandbox)
        existing = families.get(fam.name)
        if existing is not None:
            existing.samples.extend(fam.samples)
            if fam.help:
                existing.help = fam.help
            if fam.type:
                existing.type = fam.type
        else:
            families[fam.name] = fam
    return families


def merge_metric_families(target: MetricFamilyMap, snapshot: MetricFamilyMap) -> None:
    for name, incoming in snapshot.items():
        existing = target.get(name)
        if existing is not None:
            if existing.type != incoming.type or existing.help != incoming.help:
                raise ValueError(f'指标 "{name}" 在不同容器中的定义不一致')
            existing.samples.extend(incoming.samples)
        else:
            target[name] = MetricFamily(
                name=incoming.name,
                help=incoming.help,
                type=incoming.type,
                samples=list(incoming.samples),
            )


def format_prometheus_text(families: MetricFamilyMap) -> str:
    lines: list[str] = []
    for name in sorted(families.keys()):
        fam = families[name]
        if fam.help != "":
            lines.append(f"# HELP {name} {fam.help}")
        if fam.type != "":
            lines.append(f"# TYPE {name} {fam.type}")
        for sample in fam.samples:
            lines.append(_format_sample(sample))
    return "" if not lines else "\n".join(lines) + "\n"
