"""Digest, JSON, dataclass serialization, statistics, concurrency, and Markdown table utilities."""

from __future__ import annotations

import concurrent.futures
import dataclasses
import hashlib
import json
import os
import shutil
import statistics
import types
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Any, TypeVar, Union, get_args, get_origin, get_type_hints

from tabulate import tabulate

_I = TypeVar("_I")
_T = TypeVar("_T")
_M = TypeVar("_M", bound="JsonModel")

OMIT_NONE: dict[str, Any] = {"omit_none": True}
OMIT_EMPTY: dict[str, Any] = {"omit_empty": True}
JSON_SKIP: dict[str, Any] = {"json_skip": True}


def _coerce_value(hint: Any, value: Any) -> Any:
    if hint is Any:
        return value
    origin = get_origin(hint)
    if origin in (Union, types.UnionType):
        args = [a for a in get_args(hint) if a is not type(None)]
        if value is None:
            return None
        return _coerce_value(args[0], value) if args else value
    if origin is list:
        elem = get_args(hint)[0]
        return [_coerce_value(elem, item) for item in (value or ())]
    if origin is tuple:
        tuple_args = get_args(hint)
        elem = tuple_args[0] if tuple_args else Any
        return tuple(_coerce_value(elem, item) for item in (value or ()))
    if origin is dict:
        key_t, val_t = get_args(hint)
        return {_coerce_value(key_t, k): _coerce_value(val_t, v) for k, v in (value or {}).items()}
    if isinstance(hint, type) and dataclasses.is_dataclass(hint):
        if isinstance(value, hint):
            return value
        if hasattr(hint, "from_json"):
            return hint.from_json(value or {})
        return from_json_data(hint, value or {})
    if hint is str:
        return "" if value is None else str(value)
    if hint is bool:
        return bool(value)
    if hint is int:
        return 0 if value is None else int(value)
    if hint is float:
        return 0.0 if value is None else float(value)
    return value


def to_json_data(value: Any) -> Any:
    """Recursively convert JsonModel / dataclasses / containers into JSON-safe objects."""
    if isinstance(value, JsonModel) and type(value).to_json is not JsonModel.to_json:
        return value.to_json()
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return dataclass_to_json(value)
    if isinstance(value, (list, tuple)):
        return [to_json_data(v) for v in value]
    if isinstance(value, dict):
        return {k: to_json_data(v) for k, v in value.items()}
    return value


def dataclass_to_json(obj: Any) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for f in dataclasses.fields(obj):
        meta = f.metadata
        if meta.get("json_skip"):
            continue
        val = getattr(obj, f.name)
        if meta.get("omit_none") and val is None:
            continue
        if meta.get("omit_empty") and not val:
            continue
        out[str(meta.get("json_name", f.name))] = to_json_data(val)
    return out


def from_json_data(cls: type[_T], data: Mapping[str, Any]) -> _T:
    """Decode a JSON mapping into dataclass `cls`, honoring json_name metadata and defaults."""
    hints = get_type_hints(cls)
    kwargs: dict[str, Any] = {}
    for f in dataclasses.fields(cls):  # type: ignore[arg-type]
        meta = f.metadata
        if meta.get("json_skip"):
            continue
        key = str(meta.get("json_name", f.name))
        if key in data:
            kwargs[f.name] = _coerce_value(hints[f.name], data[key])
        elif f.default is dataclasses.MISSING and f.default_factory is dataclasses.MISSING:
            kwargs[f.name] = _coerce_value(hints[f.name], None)
    return cls(**kwargs)


class JsonModel:
    """Mixin giving dataclasses declarative to_json()/from_json() via field metadata."""

    def to_json(self) -> dict[str, Any]:
        return dataclass_to_json(self)

    @classmethod
    def from_json(cls: type[_M], data: Mapping[str, Any]) -> _M:
        return from_json_data(cls, data)


def file_digest(path: str | Path) -> str:
    """Return lowercase SHA-256 hex digest of a file using streaming hashlib.file_digest."""
    with open(path, "rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def file_stamp(path: str | Path) -> str:
    """Return '<sha256> <size>' fingerprint for cache validation."""
    p = Path(path)
    return f"{file_digest(p)} {p.stat().st_size}"


def valid_digest(value: str) -> bool:
    if len(value) != 64:
        return False
    try:
        bytes.fromhex(value)
    except ValueError:
        return False
    return True


def read_json(path: str | Path) -> Any:
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def write_json(path: str | Path, value: Any) -> None:
    dst = Path(path)
    dst.parent.mkdir(parents=True, exist_ok=True)
    encoded = json.dumps(to_json_data(value), indent=2, ensure_ascii=False) + "\n"
    dst.write_text(encoded, encoding="utf-8")


def copy_file(src: str | Path, dst: str | Path, mode: int = 0o755) -> None:
    dst_path = Path(dst)
    dst_path.parent.mkdir(parents=True, exist_ok=True)
    if dst_path.exists() or dst_path.is_symlink():
        dst_path.unlink()
    shutil.copyfile(src, dst_path)
    os.chmod(dst_path, mode)


def calc_median(values: Sequence[float]) -> float:
    return float(statistics.median(values)) if values else 0.0


def round_to(val: float, places: int) -> float:
    return round(val, places)


def parallel_map(items: Sequence[_I], jobs: int, work: Callable[[_I], _T]) -> list[_T]:
    """Execute work(item) across up to `jobs` threads, preserving input order."""
    count = len(items)
    if count <= 0:
        return []
    workers = max(1, min(jobs, count))
    if workers == 1:
        return [work(item) for item in items]
    results: list[_T | None] = [None] * count
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        future_map = {pool.submit(work, item): i for i, item in enumerate(items)}
        errors: list[BaseException] = []
        for fut in concurrent.futures.as_completed(future_map):
            idx = future_map[fut]
            try:
                results[idx] = fut.result()
            except BaseException as exc:
                errors.append(exc)
        if errors:
            raise errors[0]
    return [r for r in results if r is not None]


def run_benchmark_rounds(
    rounds: int,
    items: Sequence[str],
    sides: Sequence[str],
    fn: Callable[[int, str, str], None],
    on_round_end: Callable[[int], None] | None = None,
) -> None:
    """Run benchmark rounds over items and sides, reversing side order on odd rounds."""
    item_list = list(items) if items else [""]
    for round_idx in range(rounds):
        order = list(sides)
        if round_idx % 2 == 1:
            order.reverse()
        for item in item_list:
            for side in order:
                fn(round_idx, item, side)
        if on_round_end is not None:
            on_round_end(round_idx)


def render_markdown_table(
    headers: Sequence[str],
    rows: Sequence[Sequence[Any]],
    *,
    colalign: Sequence[str] | None = None,
) -> str:
    """Render a GFM Markdown table using tabulate."""
    return tabulate(
        rows,
        headers=headers,
        tablefmt="github",
        colalign=tuple(colalign) if colalign is not None else None,
        disable_numparse=True,
    )
