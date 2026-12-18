"""Upstream shard/run/target report schemas, GTest parsing, coverage, and shard execution."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from ..core.context import DeviceContext
from ..core.native_runner import cleanup_runsc, wait_until
from ..core.stats import file_digest, parallel_map, write_json
from .policy import PlannedShard, TargetPolicy, UpstreamPlan

_GTEST_COMPLETED_RE = re.compile(
    r"(?m)\[\s*(OK|FAILED|SKIPPED)\s*\] ([^ ,]+)(?:, where[^\n]*)? \(\d+ ms\)"
)
_GTEST_STARTED_RE = re.compile(r"\[ RUN\s*\] (\S+)")
_GTEST_FAILURE_RE = re.compile(r":\d+: Failure\b|\[\s*FAILED\s*\]")


@dataclass
class RunReport:
    label: str
    rc: int = 0
    error_present: bool = False
    error: str | None = None
    command: list[str] = field(default_factory=list)
    container_id: str = ""
    config: str = ""
    config_sha256: str = ""
    started: list[str] = field(default_factory=list)
    completed: list[str] = field(default_factory=list)
    failed: list[str] = field(default_factory=list)
    exit_completed: list[str] = field(default_factory=list)
    cases: list[str] | None = None
    timings_seconds: dict[str, float] | None = None
    process_rc: int | None = None
    fixture_error: str | None = None

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> RunReport:
        has_err = "error" in data
        raw_err = data.get("error")
        raw_prc = data.get("process_rc")
        raw_fe = data.get("fixture_error")
        raw_cases = data.get("cases")
        raw_timings = data.get("timings_seconds")
        return cls(
            label=str(data.get("label") or ""),
            rc=int(data.get("rc", 0)),
            error_present=has_err,
            error=str(raw_err) if raw_err is not None else None,
            command=[str(x) for x in (data.get("command") or [])],
            container_id=str(data.get("container_id") or ""),
            config=str(data.get("config") or ""),
            config_sha256=str(data.get("config_sha256") or ""),
            started=[str(x) for x in (data.get("started") or [])],
            completed=[str(x) for x in (data.get("completed") or [])],
            failed=[str(x) for x in (data.get("failed") or [])],
            exit_completed=[str(x) for x in (data.get("exit_completed") or [])],
            cases=[str(x) for x in raw_cases] if raw_cases is not None else None,
            timings_seconds={str(k): float(v) for k, v in raw_timings.items()}
            if raw_timings is not None
            else None,
            process_rc=int(raw_prc) if raw_prc is not None else None,
            fixture_error=str(raw_fe) if raw_fe is not None else None,
        )

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {"label": self.label, "rc": self.rc}
        if self.error_present:
            out["error"] = self.error
        if self.command:
            out["command"] = list(self.command)
        if self.container_id:
            out["container_id"] = self.container_id
        if self.config:
            out["config"] = self.config
        if self.config_sha256:
            out["config_sha256"] = self.config_sha256
        out["started"] = list(self.started)
        out["completed"] = list(self.completed)
        out["failed"] = list(self.failed)
        out["exit_completed"] = list(self.exit_completed)
        if self.cases is not None:
            out["cases"] = list(self.cases)
        if self.timings_seconds is not None:
            out["timings_seconds"] = dict(self.timings_seconds)
        if self.process_rc is not None:
            out["process_rc"] = self.process_rc
        if self.fixture_error is not None:
            out["fixture_error"] = self.fixture_error
        return out


@dataclass
class ShardReport:
    index: int
    timeout_seconds: int
    rc: int = 0
    started_monotonic_ns: int = 0
    deadline_monotonic_ns: int = 0
    started_monotonic: float = 0.0
    deadline_monotonic: float = 0.0
    elapsed_seconds: float = 0.0
    expected: list[str] = field(default_factory=list)
    completed: list[str] = field(default_factory=list)
    failed: list[str] = field(default_factory=list)
    missing: list[str] = field(default_factory=list)
    unexpected: list[str] = field(default_factory=list)
    duplicates: list[str] = field(default_factory=list)
    runs: list[RunReport] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> ShardReport:
        return cls(
            index=int(data.get("index", 0)),
            rc=int(data.get("rc", 0)),
            timeout_seconds=int(data.get("timeout_seconds", 0)),
            started_monotonic_ns=int(data.get("started_monotonic_ns", 0)),
            deadline_monotonic_ns=int(data.get("deadline_monotonic_ns", 0)),
            started_monotonic=float(data.get("started_monotonic", 0.0)),
            deadline_monotonic=float(data.get("deadline_monotonic", 0.0)),
            elapsed_seconds=float(data.get("elapsed_seconds", 0.0)),
            expected=[str(x) for x in (data.get("expected") or [])],
            completed=[str(x) for x in (data.get("completed") or [])],
            failed=[str(x) for x in (data.get("failed") or [])],
            missing=[str(x) for x in (data.get("missing") or [])],
            unexpected=[str(x) for x in (data.get("unexpected") or [])],
            duplicates=[str(x) for x in (data.get("duplicates") or [])],
            runs=[RunReport.from_json(r) for r in (data.get("runs") or [])],
            errors=[str(x) for x in (data.get("errors") or [])],
        )

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "index": self.index,
            "rc": self.rc,
            "timeout_seconds": self.timeout_seconds,
        }
        if self.started_monotonic_ns:
            out["started_monotonic_ns"] = self.started_monotonic_ns
        if self.deadline_monotonic_ns:
            out["deadline_monotonic_ns"] = self.deadline_monotonic_ns
        if self.started_monotonic:
            out["started_monotonic"] = self.started_monotonic
        if self.deadline_monotonic:
            out["deadline_monotonic"] = self.deadline_monotonic
        out.update(
            {
                "elapsed_seconds": self.elapsed_seconds,
                "expected": list(self.expected),
                "completed": list(self.completed),
                "failed": list(self.failed),
                "missing": list(self.missing),
                "unexpected": list(self.unexpected),
                "duplicates": list(self.duplicates),
                "runs": [r.to_json() for r in self.runs],
                "errors": list(self.errors),
            }
        )
        return out


@dataclass
class TargetReport:
    target: str
    policy: TargetPolicy
    rc: int = 0
    error: str = ""
    shards: list[ShardReport] = field(default_factory=list)
    elapsed_seconds: float = 0.0
    expected: list[str] = field(default_factory=list)
    completed: list[str] = field(default_factory=list)
    failed: list[str] = field(default_factory=list)
    missing: list[str] = field(default_factory=list)
    unexpected: list[str] = field(default_factory=list)
    duplicates: list[str] = field(default_factory=list)
    errors: list[str] | None = None
    runs: list[RunReport] = field(default_factory=list)
    empty_compiled: bool | None = None
    jobs: int = 0
    peak_active_kernels: int | None = None

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> TargetReport:
        raw_ec = data.get("empty_compiled_target")
        raw_peak = data.get("peak_active_kernels")
        raw_errors = data.get("errors")
        return cls(
            target=str(data.get("target") or ""),
            rc=int(data.get("rc", 0)),
            error=str(data.get("error") or ""),
            policy=TargetPolicy.from_json(data.get("policy") or {}),
            shards=[ShardReport.from_json(s) for s in (data.get("shards") or [])],
            elapsed_seconds=float(data.get("elapsed_seconds", 0.0)),
            expected=[str(x) for x in (data.get("expected") or [])],
            completed=[str(x) for x in (data.get("completed") or [])],
            failed=[str(x) for x in (data.get("failed") or [])],
            missing=[str(x) for x in (data.get("missing") or [])],
            unexpected=[str(x) for x in (data.get("unexpected") or [])],
            duplicates=[str(x) for x in (data.get("duplicates") or [])],
            errors=[str(x) for x in raw_errors] if raw_errors is not None else None,
            runs=[RunReport.from_json(r) for r in (data.get("runs") or [])],
            empty_compiled=bool(raw_ec) if raw_ec is not None else None,
            jobs=int(data.get("jobs", 0)),
            peak_active_kernels=int(raw_peak) if raw_peak is not None else None,
        )

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {"target": self.target, "rc": self.rc}
        if self.error:
            out["error"] = self.error
        out.update(
            {
                "policy": self.policy.to_json(),
                "shards": [s.to_json() for s in self.shards],
                "elapsed_seconds": self.elapsed_seconds,
                "expected": list(self.expected),
                "completed": list(self.completed),
                "failed": list(self.failed),
                "missing": list(self.missing),
                "unexpected": list(self.unexpected),
                "duplicates": list(self.duplicates),
            }
        )
        if self.errors is not None:
            out["errors"] = list(self.errors)
        out["runs"] = [r.to_json() for r in self.runs]
        if self.empty_compiled is not None:
            out["empty_compiled_target"] = self.empty_compiled
        if self.jobs:
            out["jobs"] = self.jobs
        if self.peak_active_kernels is not None:
            out["peak_active_kernels"] = self.peak_active_kernels
        return out


def coverage(
    expected: Sequence[str],
    completed: Sequence[str],
) -> tuple[list[str], list[str], list[str]]:
    want = set(expected)
    seen: dict[str, int] = {}
    for name in completed:
        seen[name] = seen.get(name, 0) + 1
    missing = sorted(name for name in want if seen.get(name, 0) == 0)
    unexpected = sorted(name for name in seen if name not in want)
    duplicates = sorted(name for name, count in seen.items() if count > 1)
    return missing, unexpected, duplicates


def same_set(a: Sequence[str], b: Sequence[str]) -> bool:
    missing, unexpected, _ = coverage(a, b)
    return not missing and not unexpected


def parse_cases(text: str) -> list[str]:
    """Parse --gtest_list_tests output in discovery order, disabled cases included."""
    cases: list[str] = []
    suite = ""
    for raw in text.split("\n"):
        line = raw.split("#", 1)[0].rstrip(" \t\r")
        if not line:
            continue
        if not line.startswith(" ") and line.endswith("."):
            suite = line[:-1]
        elif line.startswith("  ") and suite:
            cases.append(f"{suite}.{line.strip()}")
    return cases


def apply_gtest_result(report: RunReport, text: str) -> None:
    """Populate started/completed/failed/exit_completed from GTest markers."""
    report.started = [m.group(1) for m in _GTEST_STARTED_RE.finditer(text)]
    report.completed = []
    report.failed = []
    report.exit_completed = []
    for match in _GTEST_COMPLETED_RE.finditer(text):
        status_tok, name = match.group(1), match.group(2)
        report.completed.append(name)
        if status_tok == "FAILED":
            report.failed.append(name)
    started = report.started
    if (
        report.rc == 0
        and started
        and started[-1] not in report.completed
        and not _GTEST_FAILURE_RE.search(text)
        and all(name in report.completed for name in started[:-1])
    ):
        last = started[-1]
        report.completed.append(last)
        report.exit_completed.append(last)


def record_target_report(ctx: DeviceContext, report: TargetReport) -> TargetReport:
    """Write aggregated logs, result.json, results/<target>, and print PASS/FAIL verdict."""
    logs_dir = Path(ctx.report, "logs", report.target)
    all_logs = (
        sorted(p for p in logs_dir.rglob("*.log") if p.is_file()) if logs_dir.exists() else []
    )
    aggregate = bytearray()
    for p in all_logs:
        try:
            aggregate.extend(p.read_bytes())
        except OSError:
            pass
    verdict = f"PASS {report.target}" if report.rc == 0 else f"FAIL {report.target} rc={report.rc}"
    try:
        Path(ctx.report, "logs").mkdir(parents=True, exist_ok=True)
        Path(ctx.report, "logs", f"{report.target}.log").write_bytes(bytes(aggregate))
        write_json(str(logs_dir / "result.json"), report.to_json())
        results_dir = Path(ctx.report, "results")
        results_dir.mkdir(parents=True, exist_ok=True)
        (results_dir / report.target).write_text(verdict + "\n", encoding="utf-8")
    except OSError as exc:
        print(f"{report.target}: {exc}", file=sys.stderr)
    print(f"{verdict} ({report.elapsed_seconds:.2f}s)")
    return report


class ShardExecutor:
    """Executes GTest discovery and shards through the host runsc CLI."""

    def __init__(
        self,
        ctx: DeviceContext,
        *,
        cli: str,
        run_id: str,
        jobs: int,
        gtest_filter: str,
        probe: bool,
        epoch_monotonic: float,
        base_spec_fn: Callable[..., dict[str, Any]],
    ) -> None:
        self._ctx = ctx
        self._adb = ctx.new_adb()
        self._cli = cli
        self._run_id = run_id
        self._jobs = jobs
        self._filter = gtest_filter
        self._probe = probe
        self._epoch = epoch_monotonic
        self._base_spec = base_spec_fn

    def elapsed_since_epoch(self) -> float:
        return time.monotonic() - self._epoch

    def _execute(
        self,
        command: Sequence[str],
        stdout_path: str,
        stderr_path: str,
        deadline_rel: float,
    ) -> tuple[int, str | None]:
        if deadline_rel <= self.elapsed_since_epoch():
            return 124, "upstream shard deadline exceeded"
        try:
            with open(stdout_path, "wb") as out_fh, open(stderr_path, "wb") as err_fh:
                proc = subprocess.Popen(
                    list(command),
                    stdin=subprocess.DEVNULL,
                    stdout=out_fh,
                    stderr=err_fh,
                )
                rc, timed_out = wait_until(proc, self._epoch + deadline_rel)
                if timed_out:
                    return 124, "upstream shard deadline exceeded"
                return rc, None
        except OSError as exc:
            return 1, str(exc)

    def run_cli(
        self,
        target: str,
        label: str,
        arguments: Sequence[str],
        deadline_rel: float,
    ) -> tuple[RunReport, str]:
        directory = os.path.join(self._ctx.report, "logs", target, label)
        cid = f"baseline-{target.replace('_', '-')}-{self._run_id}-{label}"
        bundle = os.path.join(self._ctx.report, "bundles", cid)
        config = os.path.join(bundle, "config.json")
        write_json(config, self._base_spec(target, *arguments))
        os.makedirs(directory, exist_ok=True)
        digest = file_digest(config)
        relative = os.path.relpath(config, self._ctx.report)
        command = self._adb.runsc_argv(self._cli, "run", "--bundle", bundle, cid)
        log_path = os.path.join(directory, "output.log")
        err_path = os.path.join(directory, "stderr.log")
        rc, message = self._execute(command, log_path, err_path, deadline_rel)
        report = RunReport(
            label=label,
            rc=rc,
            error_present=True,
            error=message,
            command=command,
            container_id=cid,
            config=relative,
            config_sha256=digest,
        )
        if report.rc != 0:
            with open(os.path.join(directory, "cleanup.log"), "wb") as cleanup_fh:
                cleanup_runsc(self._adb, self._cli, cid, out=cleanup_fh)
        text = (
            Path(log_path).read_text(encoding="utf-8", errors="replace")
            if os.path.isfile(log_path)
            else ""
        )
        apply_gtest_result(report, text)
        write_json(os.path.join(directory, "result.json"), report.to_json())
        return report, text

    def prepare(self, target: str, policy: TargetPolicy) -> UpstreamPlan:
        from .policy import plan_shards

        if self._probe:
            return UpstreamPlan(
                target=target,
                policy=policy,
                discovered=[],
                shards=[PlannedShard(index=0, selected=[], cases=[])],
            )
        deadline = self.elapsed_since_epoch() + float(policy.timeout_seconds)
        listing, text = self.run_cli(target, "discovery", ["--gtest_list_tests"], deadline)
        if listing.rc != 0:
            raise RuntimeError(f"{target}: enumeration failed with rc {listing.rc}")
        cases = parse_cases(text)
        empty = not cases and "This test program does NOT link in any test case." in text
        plan = plan_shards(target, policy, cases, self._filter)
        plan.empty_compiled = empty
        if not empty and not any(shard.cases for shard in plan.shards):
            raise RuntimeError(f"{target}: no GTest case matches; it cannot pass")
        write_json(os.path.join(self._ctx.report, "logs", target, "plan.json"), plan.to_json())
        return plan

    def _run_shard_body(
        self,
        plan: UpstreamPlan,
        shard: PlannedShard,
        prefix: str,
        deadline: float,
        report: ShardReport,
    ) -> None:
        if not self._probe:
            listing, text = self.run_cli(
                plan.target, f"{prefix}-list", ["--gtest_list_tests"], deadline
            )
            if listing.rc != 0 or parse_cases(text) != plan.discovered:
                raise RuntimeError(f"shard discovery failed (rc {listing.rc}) or changed")
        groups: list[list[str]] = []
        if self._probe or plan.empty_compiled:
            groups = [[]]
        elif plan.policy.one_sandbox and shard.cases:
            groups = [list(shard.cases)]
        elif not plan.policy.one_sandbox:
            groups = [[name] for name in shard.cases]

        for pos, cases in enumerate(groups):
            args = [f"--gtest_filter={':'.join(cases)}"] if cases else []
            result, text = self.run_cli(plan.target, f"{prefix}-case-{pos}", args, deadline)
            result.cases = cases
            if (
                plan.empty_compiled
                and "[==========] Running 0 tests from 0 test suites." not in text
            ):
                result.rc = max(result.rc, 1)
            report.runs.append(result)
            report.completed.extend(result.completed)
            report.failed.extend(result.failed)
            if result.rc != 0 or result.failed:
                report.rc = 124 if result.rc == 124 else 1
            if self.elapsed_since_epoch() >= deadline:
                report.rc = 124
                break

    def run_shard(self, plan: UpstreamPlan, shard: PlannedShard) -> ShardReport:
        started = self.elapsed_since_epoch()
        seconds = plan.policy.timeout_seconds
        deadline = started + float(seconds)
        prefix = f"shard-{shard.index}"
        report = ShardReport(
            index=shard.index,
            timeout_seconds=seconds,
            started_monotonic=started,
            deadline_monotonic=deadline,
            expected=list(shard.cases),
        )
        err_occurred = False
        try:
            self._run_shard_body(plan, shard, prefix, deadline, report)
        except Exception as exc:
            report.errors.append(str(exc))
            report.rc = 1
            err_occurred = True
        if self.elapsed_since_epoch() >= deadline and (err_occurred or report.rc != 0):
            report.rc = 124
        report.missing, report.unexpected, report.duplicates = coverage(
            shard.cases, report.completed
        )
        if (report.missing or report.unexpected or report.duplicates) and report.rc == 0:
            report.rc = 1
        report.elapsed_seconds = self.elapsed_since_epoch() - started
        try:
            write_json(
                os.path.join(self._ctx.report, "logs", plan.target, f"{prefix}.json"),
                report.to_json(),
            )
        except OSError as exc:
            report.errors.append(str(exc))
            report.rc = max(report.rc, 1)
        return report

    def run_targets(self, plans: Sequence[UpstreamPlan]) -> list[TargetReport]:
        queue: list[tuple[UpstreamPlan, PlannedShard]] = [
            (plan, shard) for plan in plans for shard in plan.shards
        ]
        results = parallel_map(
            queue,
            self._jobs,
            lambda item: self.run_shard(item[0], item[1]),
        )
        reports: list[TargetReport] = []
        offset = 0
        for plan in plans:
            shards = results[offset : offset + len(plan.shards)]
            offset += len(plan.shards)
            reports.append(self._finish_target(plan, shards))
        return reports

    def _finish_target(
        self,
        plan: UpstreamPlan,
        shards: Sequence[ShardReport],
    ) -> TargetReport:
        report = TargetReport(
            target=plan.target,
            policy=plan.policy,
            shards=list(shards),
            empty_compiled=plan.empty_compiled,
        )
        first = shards[0].started_monotonic if shards else 0.0
        last = 0.0
        for shard in shards:
            report.expected.extend(shard.expected)
            report.completed.extend(shard.completed)
            report.failed.extend(shard.failed)
            report.runs.extend(shard.runs)
            first = min(first, shard.started_monotonic)
            last = max(last, shard.started_monotonic + shard.elapsed_seconds)
            if shard.rc == 124:
                report.rc = 124
            elif shard.rc != 0 and report.rc == 0:
                report.rc = 1
        report.elapsed_seconds = last - first
        report.missing, report.unexpected, report.duplicates = coverage(
            report.expected, report.completed
        )
        if (report.missing or report.unexpected or report.duplicates) and report.rc == 0:
            report.rc = 1
        return record_target_report(self._ctx, report)
