"""Linux ntsync kselftest & contract/bench probe runner and TAP coverage parser."""

from __future__ import annotations

import json
import os
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ..core.bazel import bazel_build_outputs, target_outputs
from ..core.context import DeviceContext, ExitCodeError, check_exit_code
from ..core.stats import read_json, write_json
from .runner import run_upstream_with_bins
from .shard import coverage

NTSYNC_TARGETS: tuple[str, ...] = (
    "linux_ntsync_test",
    "ntsync_contract_test",
    "ntsync_bench_test",
)
_TAP_RECORD_RE = re.compile(r"(?m)^(not )?ok \d+ (.+)$")
_KSELFTEST_CASE_RE = re.compile(r"(?m)^TEST\(([^)]+)\)")


@dataclass(frozen=True)
class TapReport:
    expected: list[str]
    completed: list[str]
    failed: list[str]
    missing: list[str]
    extra: list[str]
    skipped: list[str]

    def to_json(self) -> dict[str, Any]:
        return {
            "expected": list(self.expected),
            "completed": list(self.completed),
            "failed": list(self.failed),
            "missing": list(self.missing),
            "extra": list(self.extra),
            "skipped": list(self.skipped),
        }


def parse_tap_report(source_path: str, log_path: str) -> tuple[TapReport, bool]:
    source_text = Path(source_path).read_text(encoding="utf-8", errors="replace")
    expected = [f"global.{m.group(1)}" for m in _KSELFTEST_CASE_RE.finditer(source_text)]
    log_text = Path(log_path).read_text(encoding="utf-8", errors="replace")
    completed: list[str] = []
    failed: list[str] = []
    skipped: list[str] = []
    for match in _TAP_RECORD_RE.finditer(log_text):
        rest = match.group(2)
        if " # " in rest:
            name_part, annotation = rest.split(" # ", 1)
        else:
            name_part, annotation = rest, ""
        name = name_part.strip()
        completed.append(name)
        if match.group(1):
            failed.append(name)
        if "SKIP" in annotation.upper():
            skipped.append(name)
    missing, extra, duplicates = coverage(expected, completed)
    ok = not (failed or missing or extra or duplicates)
    return (
        TapReport(
            expected=expected,
            completed=completed,
            failed=failed,
            missing=missing,
            extra=extra,
            skipped=skipped,
        ),
        ok,
    )


def run_ntsync(ctx: DeviceContext) -> None:
    outputs, _ = bazel_build_outputs(
        ctx,
        "",
        "//tests/ntsync:all_bins",
        "//tests/ntsync:ntsync_sources",
    )
    bins = target_outputs(outputs, "//tests/ntsync:all_bins")
    bin_files = {os.path.basename(p): p for p in bins}
    for target in NTSYNC_TARGETS:
        if target not in bin_files:
            raise RuntimeError(f"missing {target} in //tests/ntsync:all_bins")
    src_files = target_outputs(outputs, "//tests/ntsync:ntsync_sources")
    by_base = {os.path.basename(p): p for p in src_files}

    failed = False
    try:
        run_upstream_with_bins(
            ctx,
            probe=True,
            jobs=1,
            targets=NTSYNC_TARGETS,
            bin_files=bin_files,
        )
    except ExitCodeError:
        failed = True

    reports: dict[str, dict[str, Any]] = {}
    sources = {
        "linux_ntsync_test": by_base["ntsync.c"],
        "ntsync_contract_test": by_base["contract.c"],
    }
    for target, src_path in sources.items():
        log_path = os.path.join(ctx.report, "logs", target, "shard-0-case-0", "output.log")
        report, ok = parse_tap_report(src_path, log_path)
        failed = failed or not ok
        reports[target] = report.to_json()

    bench_log = Path(
        ctx.report, "logs", "ntsync_bench_test", "shard-0-case-0", "output.log"
    ).read_text(encoding="utf-8", errors="replace")
    benchmarks: list[Any] = []
    for line in bench_log.splitlines():
        if line.startswith("{"):
            try:
                benchmarks.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    failed = failed or len(benchmarks) != 1
    linux_source = read_json(by_base["manifest.json"])
    result = {
        "tests": reports,
        "benchmark": benchmarks,
        "failed": failed,
        "linux_source": linux_source,
    }
    write_json(os.path.join(ctx.report, "ntsync-results.json"), result)
    print(json.dumps(result, indent=2))
    if failed:
        check_exit_code(1)
