"""Formal upstream baseline verification, single-run recovery, and layered comparison."""

from __future__ import annotations

import json
import os
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any

from ..core.context import DeviceContext, check_exit_code
from ..core.stats import read_json, valid_digest
from .fixtures import EXTERNAL_TARGETS
from .policy import (
    PlannedShard,
    TargetPolicy,
    UpstreamPlan,
    UpstreamPolicy,
    load_upstream_policy,
    plan_shards,
)
from .shard import ShardReport, TargetReport, coverage, same_set

MINIMUM_PASS = 229


@dataclass(frozen=True)
class FrozenRun:
    execution_policy: Any
    target_policy: dict[str, TargetPolicy]
    jobs: int
    gtest_filter: str | None
    kind: str
    targets: list[str]
    elf: dict[str, str]
    rootfs_inputs: dict[str, str]
    apk: str
    device: str
    arch: str
    test_apk: str
    cli: str

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> FrozenRun:
        gf = data.get("gtest_filter")
        raw_tp = data.get("target_policy") or {}
        return cls(
            execution_policy=data.get("execution_policy"),
            target_policy={str(k): TargetPolicy.from_json(v) for k, v in raw_tp.items()},
            jobs=int(data.get("jobs", 0)),
            gtest_filter=str(gf) if gf is not None else None,
            kind=str(data.get("kind") or ""),
            targets=[str(x) for x in (data.get("targets") or [])],
            elf={str(k): str(v) for k, v in (data.get("elf") or {}).items()},
            rootfs_inputs={str(k): str(v) for k, v in (data.get("rootfs_inputs") or {}).items()},
            apk=str(data.get("apk") or ""),
            device=str(data.get("device") or ""),
            arch=str(data.get("arch") or ""),
            test_apk=str(data.get("test_apk") or ""),
            cli=str(data.get("cli") or ""),
        )

    def same_target_inputs(self, other: FrozenRun, target: str) -> bool:
        pol = self.target_policy.get(target)
        if pol is None or other.target_policy.get(target) != pol:
            return False
        if (target in EXTERNAL_TARGETS or not pol.one_sandbox) and (
            not self.test_apk or self.test_apk != other.test_apk
        ):
            return False
        return (
            self.device == other.device
            and self.arch == other.arch
            and self.apk == other.apk
            and self.cli == other.cli
            and valid_digest(self.cli)
            and bool(self.elf.get(target))
            and self.elf.get(target) == other.elf.get(target)
            and self.rootfs_inputs == other.rootfs_inputs
        )


@dataclass
class UpstreamSummary:
    total: int
    passed: int
    failed: list[str]
    apk: str
    cli: str
    targets: list[TargetReport]

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> UpstreamSummary:
        return cls(
            total=int(data.get("total", 0)),
            passed=int(data.get("pass", 0)),
            failed=[str(x) for x in (data.get("failed") or [])],
            apk=str(data.get("apk") or ""),
            cli=str(data.get("cli") or ""),
            targets=[TargetReport.from_json(t) for t in (data.get("targets") or [])],
        )


def same_json(a: Any, b: Any) -> bool:
    return bool(json.loads(json.dumps(a)) == json.loads(json.dumps(b)))


def verify_shard(shard: ShardReport, planned: PlannedShard, policy: TargetPolicy) -> None:
    if shard.started_monotonic_ns != 0 or shard.deadline_monotonic_ns != 0:
        interval = float(shard.deadline_monotonic_ns - shard.started_monotonic_ns) / 1e9
    else:
        interval = shard.deadline_monotonic - shard.started_monotonic
    if shard.index != planned.index:
        raise ValueError("shards are out of order")
    if shard.timeout_seconds != policy.timeout_seconds or shard.expected != planned.cases:
        raise ValueError("budget or membership changed")
    if abs(interval - float(policy.timeout_seconds)) > 1e-6:
        raise ValueError(f"actual deadline {interval:.6f}s differs from the upstream budget")
    if shard.rc != 0:
        return
    _, _, duplicates = coverage(planned.cases, shard.completed)
    if (
        not same_set(shard.completed, planned.cases)
        or duplicates
        or shard.failed
        or shard.errors
        or shard.elapsed_seconds > interval
    ):
        raise ValueError("passing shard lacks complete, in-budget coverage")
    if not policy.one_sandbox:
        identities = {r.container_id for r in shard.runs}
        if len(shard.runs) != len(planned.cases) or len(identities) != len(planned.cases):
            raise ValueError("isolated cases reused a Kernel")
    elif planned.cases and (len(shard.runs) != 1 or shard.runs[0].cases != planned.cases):
        raise ValueError("one-sandbox shard was split across invocations")


def verify_target(
    policy_set: UpstreamPolicy,
    directory: str,
    report: TargetReport,
    policy: TargetPolicy,
) -> None:
    declared = policy_set.targets.get(report.target)
    if declared is not None:
        if policy != declared:
            raise ValueError("upstream policy was overridden")
    elif policy.budget_source != "supplemental-explicit" or policy.timeout_seconds <= 0:
        raise ValueError("missing explicit supplemental diagnostic budget")
    if report.policy != policy:
        raise ValueError("result policy differs from the frozen input")
    plan = UpstreamPlan.from_json(
        read_json(os.path.join(directory, "logs", report.target, "plan.json"))
    )
    resolved = plan_shards(report.target, policy, plan.discovered, "")
    if (
        not same_json([s.to_json() for s in plan.shards], [s.to_json() for s in resolved.shards])
        or plan.discovery_sha256 != resolved.discovery_sha256
    ):
        raise ValueError("shard membership differs from the upstream discovery indices")
    if len(report.shards) != policy.shard_count:
        raise ValueError("missing or duplicated shard")
    for idx, shard in enumerate(report.shards):
        try:
            verify_shard(shard, resolved.shards[idx], policy)
        except ValueError as exc:
            raise ValueError(f"shard {idx}: {exc}") from exc
        if report.rc == 0 and shard.rc != 0:
            raise ValueError(f"passing target contains failed shard {idx}")
    if report.rc == 0 and report.failed:
        raise ValueError("passing target hides a failed GTest case")


def verify_run(
    policy_set: UpstreamPolicy,
    directory: str,
    summary: UpstreamSummary,
    frozen: FrozenRun,
    single_target: str = "",
) -> None:
    required = [single_target] if single_target else list(policy_set.binaries)
    if not same_json(frozen.execution_policy, policy_set.frozen):
        raise ValueError("execution policy is missing or differs from the fixed release")
    if not single_target and frozen.jobs != 2:
        raise ValueError("a full baseline requires Jobs2")
    if frozen.gtest_filter is not None or frozen.kind != "upstream":
        raise ValueError("acceptance requires unfiltered upstream binaries")
    if (
        len(frozen.targets) != len(required)
        or not same_set(frozen.targets, required)
        or len(frozen.elf) != len(required)
    ):
        raise ValueError("frozen binaries do not match the required target set")
    if not valid_digest(frozen.cli):
        raise ValueError("freeze.json lacks a usable CLI fingerprint")
    if summary.apk != frozen.apk or summary.cli != frozen.cli:
        raise ValueError("the results belong to another installation than freeze.json")
    names = [r.target for r in summary.targets]
    _, _, duplicates = coverage(frozen.targets, names)
    if duplicates or not same_set(names, frozen.targets):
        raise ValueError("target coverage differs from freeze.json")
    for report in summary.targets:
        tp = frozen.target_policy.get(report.target)
        if tp is None:
            raise ValueError(f"{report.target}: missing frozen target policy")
        try:
            verify_target(policy_set, directory, report, tp)
        except Exception as exc:
            raise ValueError(f"{report.target}: {exc}") from exc


def read_verified_run(
    policy_set: UpstreamPolicy,
    path: str,
    single_target: str = "",
) -> tuple[UpstreamSummary, FrozenRun]:
    summary = UpstreamSummary.from_json(read_json(path))
    directory = os.path.dirname(path)
    frozen = FrozenRun.from_json(read_json(os.path.join(directory, "freeze.json")))
    verify_run(policy_set, directory, summary, frozen, single_target)
    return summary, frozen


def load_run(policy_set: UpstreamPolicy, path: str) -> tuple[list[TargetReport], FrozenRun]:
    full, frozen = read_verified_run(policy_set, path, "")
    recovered = 0
    for idx, target in enumerate(full.targets):
        if target.rc == 0:
            continue
        single_dir = os.path.join(os.path.dirname(path), "single-runs", target.target)
        if not os.path.exists(single_dir):
            continue
        try:
            single, inputs = read_verified_run(
                policy_set, os.path.join(single_dir, "summary.json"), target.target
            )
        except Exception as exc:
            raise ValueError(f"single run {single_dir}: {exc}") from exc
        if not frozen.same_target_inputs(inputs, target.target):
            raise ValueError(
                f"single run {single_dir} differs in device, installation or target inputs"
            )
        candidate = single.targets[0]
        if candidate.rc == 0:
            for k, shard in enumerate(candidate.shards):
                if target.shards[k].expected != shard.expected:
                    raise ValueError(f"single run {single_dir}: shard {k} test membership changed")
            full.targets[idx] = candidate
            recovered += 1
            print(f"{target.target}：全量 rc={target.rc}，完整单跑通过（{single_dir}）")
    if recovered > 0:
        print(
            f"原始全量 {full.passed}/{full.total}，计入单跑后 {full.passed + recovered}/{full.total}"
        )
    return full.targets, frozen


@dataclass
class ComparisonLayer:
    name: str
    reference: set[str]
    current: set[str]
    cover: set[str]

    def print_verdict(self) -> bool:
        regressed = sorted(k for k in self.reference if k in self.cover and k not in self.current)
        missing = sorted(k for k in self.reference if k not in self.cover)
        added = [k for k in self.current if k not in self.reference]
        verdict = "不通过" if (regressed or missing) else "零回退"
        print(
            f"{self.name}：参考通过 {len(self.reference)}，本轮通过 {len(self.current)}，"
            f"新增通过 {len(added)}；{verdict}"
        )
        _print_keys("回退", regressed)
        _print_keys("覆盖缺失", missing)
        return not regressed and not missing


def _print_keys(title: str, keys: Sequence[str]) -> None:
    shown = 20
    for key in keys[:shown]:
        print(f"  {title} {key}")
    if len(keys) > shown:
        print(f"  {title}另有 {len(keys) - shown} 项")


def build_layers(
    previous: Sequence[TargetReport],
    current: Sequence[TargetReport],
) -> list[ComparisonLayer]:
    layers = [ComparisonLayer(n, set(), set(), set()) for n in ("target", "shard", "body")]
    for reports, is_current in ((previous, False), (current, True)):
        for report in reports:
            entries: list[tuple[int, str, bool]] = [(0, report.target, report.rc == 0)]
            for shard in report.shards:
                entries.append((1, f"{report.target}#shard{shard.index}", shard.rc == 0))
            completed_set = set(report.completed)
            failed_set = set(report.failed)
            for name in report.expected:
                entries.append(
                    (
                        2,
                        f"{report.target}::{name}",
                        name in completed_set and name not in failed_set,
                    )
                )
            for idx, key, passed in entries:
                if is_current:
                    layers[idx].cover.add(key)
                    if passed:
                        layers[idx].current.add(key)
                elif passed:
                    layers[idx].reference.add(key)
    return layers


def compare_runs(
    policy_set: UpstreamPolicy,
    previous: Sequence[TargetReport],
    current: Sequence[TargetReport],
    pass_sets: Mapping[str, Sequence[str]],
    reference: str,
) -> bool:
    ran = {r.target for r in current}
    passed = {r.target for r in current if r.rc == 0}
    formal = sum(1 for t in ran if t in policy_set.targets and t in passed)
    declared = sum(1 for t in ran if t in policy_set.targets)
    supplemental = sum(1 for t in ran if t not in policy_set.targets and t in passed)
    extra = sum(1 for t in ran if t not in policy_set.targets)
    accepted = formal >= MINIMUM_PASS
    print(f"上游声明目标通过 {formal}/{declared}（下限 {MINIMUM_PASS}）")
    print(f"补充诊断通过 {supplemental}/{extra}")
    for name in sorted(pass_sets):
        missing = [t for t in pass_sets[name] if t not in ran]
        regressed = [t for t in pass_sets[name] if t in ran and t not in passed]
        if missing or regressed:
            verdict = "不通过"
            accepted = False
        else:
            verdict = "零回退"
        print(f"{name}（{len(pass_sets[name])} 项）：{verdict}")
        _print_keys("回退", regressed)
        _print_keys("未运行", missing)
    print("逐层参考：" + reference)
    for layer in build_layers(previous, current):
        accepted = layer.print_verdict() and accepted
    failed = sorted(t for t in ran if t not in passed)
    if failed:
        print(f"验收未通过：{' '.join(failed)}")
    print("结论：通过" if accepted else "结论：不通过")
    return accepted


def run_upstream_compare(
    ctx: DeviceContext,
    *,
    reference_run: str,
    pass_sets_path: str,
    summary_path: str,
) -> None:
    if not reference_run or not summary_path:
        raise ValueError("upstream-compare requires --reference-run and SUMMARY.json")
    policy_set = load_upstream_policy(ctx)
    try:
        current, frozen = load_run(policy_set, ctx.path(summary_path))
        previous, prev_frozen = load_run(policy_set, ctx.path(reference_run))
        if frozen.elf != prev_frozen.elf or frozen.rootfs_inputs != prev_frozen.rootfs_inputs:
            raise ValueError("参考轮与本轮的原 ELF 或 rootfs 输入不同")
    except Exception as exc:
        print(f"上游执行口径核验失败: {exc}")
        check_exit_code(1)
    raw_sets = read_json(ctx.path(pass_sets_path))
    sets = {str(k): [str(x) for x in v] for k, v in raw_sets.items()}
    if not compare_runs(policy_set, previous, current, sets, reference_run):
        check_exit_code(1)
