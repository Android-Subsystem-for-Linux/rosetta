"""Upstream host-fixture and isolated-kernel instrumentation execution."""

from __future__ import annotations

import io
import os
import subprocess
import tarfile
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Any

from devtools_common.adb_core import APP_PACKAGE
from devtools_common.duration import format_go_duration
from devtools_common.subprocess_util import shell_quote

from ..core.context import DeviceContext
from ..core.native_runner import run_with_deadline
from ..core.stats import read_json, write_json
from ..core.workspace import DeviceWorkspace
from ..ops.instrument import TEST_PACKAGE
from .policy import TargetPolicy, UpstreamPlan
from .shard import TargetReport, record_target_report, same_set

EXTERNAL_TARGETS: frozenset[str] = frozenset(
    {
        "host_pty_test",
        "connect_external_test",
        "bind_external_test",
        "pipe_external_test",
    }
)

EXTRA_NIC_TARGETS: frozenset[str] = frozenset(
    {
        "socket_bind_to_device_test",
        "socket_bind_to_device_sequence_test",
        "socket_bind_to_device_distribution_test",
    }
)


def _run_fixture_instrument(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    arguments: Sequence[str],
    budget_sec: float,
) -> str:
    log_path = os.path.join(ctx.report, "fixtures-instrumentation.log")
    try:
        with open(log_path, "wb") as log_fh:
            _, timed_out, spawn_err = run_with_deadline(
                ws.adb.argv("shell", shell_quote(arguments)),
                time.monotonic() + budget_sec,
                stdout=log_fh,
                stderr=log_fh,
            )
    except OSError as exc:
        return str(exc)
    if spawn_err is not None:
        return spawn_err
    if timed_out:
        return f"instrumentation exceeded {format_go_duration(budget_sec)}"
    return ""


def _retrieve_fixtures(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    targets: Sequence[str],
) -> None:
    target_set = set(targets)
    res = subprocess.run(
        ws.adb.argv(
            "exec-out",
            "run-as",
            APP_PACKAGE,
            "tar",
            "-C",
            "files",
            "-cf",
            "-",
            "upstream-fixtures",
        ),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    archive = res.stdout
    Path(ctx.report, "fixtures.tar").write_bytes(archive)
    if not archive:
        return
    try:
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as tf:
            for member in tf:
                if not member.isfile():
                    continue
                norm = os.path.normpath(member.name).replace("\\", "/")
                parts = norm.split("/")
                if (
                    len(parts) < 3
                    or parts[0] != "upstream-fixtures"
                    or parts[1] not in target_set
                    or ".." in parts
                ):
                    continue
                extracted = tf.extractfile(member)
                if extracted is None:
                    continue
                dest = Path(ctx.report, "logs", *parts[1:])
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(extracted.read())
    except tarfile.TarError:
        # Truncated/missing tar leaves fixture reports missing, which fails the targets cleanly.
        return


def fixture_report(
    report_dir: str,
    target: str,
    plan: UpstreamPlan,
    policy: TargetPolicy,
    jobs: int,
    failure: str,
) -> TargetReport:
    """Validate one test-APK target report for coverage and per-case kernel isolation."""
    missing = TargetReport(
        target=target,
        rc=1,
        policy=plan.policy,
        error=failure or "missing instrumentation target result",
    )
    result_path = os.path.join(report_dir, "logs", target, "result.json")
    try:
        report = TargetReport.from_json(read_json(result_path))
    except FileNotFoundError:
        return missing
    except Exception as exc:
        missing.error = str(exc)
        return missing

    if plan.empty_compiled:
        if report.expected or not same_set(report.expected, report.completed):
            report.rc = max(report.rc, 1)
        report.empty_compiled = True
        return report

    if not report.expected or not same_set(report.expected, report.completed):
        report.rc = max(report.rc, 1)
    if not policy.one_sandbox:
        identities = {run.container_id for run in report.runs if run.container_id}
        independent = len(report.runs) == len(report.expected) and len(identities) == len(
            report.runs
        )
        peak = report.peak_active_kernels
        bounded = report.jobs == jobs and peak is not None and 0 < peak <= jobs
        if not independent or not bounded:
            report.rc = max(report.rc, 1)
            if report.errors is None:
                report.errors = []
            report.errors.append("independent Kernel or Jobs limit evidence missing")
    return report


def run_fixtures(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    targets: Sequence[str],
    plans: Mapping[str, UpstreamPlan],
    policies: Mapping[str, TargetPolicy],
    *,
    jobs: int,
    gtest_filter: str,
    base_spec_fn: Callable[..., dict[str, Any]],
) -> list[TargetReport]:
    """Run all host-fixture and isolated-kernel targets in one AndroidJUnitRunner session."""
    ws.run_as("mkdir", "-p", "files/upstream-inputs")
    external: list[str] = []
    isolated: list[str] = []
    budget_sec = 120.0
    for target in targets:
        local = os.path.join(ctx.report, f"fixture-{target}.json")
        write_json(local, {"spec": base_spec_fn(target), "execution": plans[target]})
        name = f"fixture-{target}.json"
        ws.adb.output("push", local, ws.path(name))
        ws.run_as("cp", ws.path(name), f"files/upstream-inputs/{target}.json")
        if target in EXTERNAL_TARGETS:
            external.append(target)
        else:
            isolated.append(target)
        pol = policies[target]
        budget_sec += float(pol.timeout_seconds * pol.shard_count)

    ws.run_as("rm", "-rf", "files/upstream-fixtures")
    classes: list[str] = []
    arguments = ["am", "instrument", "-w", "-r"]
    if external:
        classes.append(f"{APP_PACKAGE}.UpstreamHostFixtureTest#externalFixtures")
        arguments.extend(["-e", "targets", ",".join(external)])
    if isolated:
        classes.append(f"{APP_PACKAGE}.UpstreamKernelIsolationTest#isolatedTargets")
        arguments.extend(["-e", "isolatedTargets", ",".join(isolated)])
    arguments.extend(["-e", "class", ",".join(classes), "-e", "jobs", str(jobs)])
    if gtest_filter:
        arguments.extend(["-e", "gtestFilter", gtest_filter])
    arguments.append(f"{TEST_PACKAGE}/androidx.test.runner.AndroidJUnitRunner")

    failure = _run_fixture_instrument(ctx, ws, arguments, budget_sec)
    _retrieve_fixtures(ctx, ws, targets)
    return [
        record_target_report(
            ctx, fixture_report(ctx.report, target, plans[target], policies[target], jobs, failure)
        )
        for target in targets
    ]
