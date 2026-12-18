"""Digest, JSON, statistics, concurrency, and Markdown table utilities."""

from __future__ import annotations

import concurrent.futures
import hashlib
import json
import os
import shutil
import statistics
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any, TypeVar

from tabulate import tabulate

_I = TypeVar("_I")
_T = TypeVar("_T")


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
    encoded = json.dumps(value, indent=2, ensure_ascii=False) + "\n"
    dst.write_text(encoded, encoding="utf-8")


def copy_file(src: str | Path, dst: str | Path, mode: int = 0o755) -> None:
    dst_path = Path(dst)
    dst_path.parent.mkdir(parents=True, exist_ok=True)
    if dst_path.exists() or dst_path.is_symlink():
        dst_path.unlink()
    shutil.copyfile(src, dst_path)
    os.chmod(dst_path, mode)


def calc_median(values: Sequence[float]) -> float:
    if not values:
        return 0.0
    return float(statistics.median(values))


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
