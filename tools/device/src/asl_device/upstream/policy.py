"""Upstream execution policy manifest, GTest filtering, shard planning, and list digest."""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Any, override

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.stats import OMIT_EMPTY, JsonModel, read_json

_CASE_PARTS_RE = re.compile(r"[./]")


@dataclass(frozen=True)
class TargetPolicy(JsonModel):
    timeout_seconds: int
    shard_count: int
    one_sandbox: bool
    budget_source: str
    label: str = field(default="", metadata=OMIT_EMPTY)
    declaration: str = field(default="", metadata=OMIT_EMPTY)
    size: str = field(default="", metadata=OMIT_EMPTY)
    timeout: str = field(default="", metadata=OMIT_EMPTY)
    timeout_explicit: bool = False

    @override
    def to_json(self) -> dict[str, Any]:
        if self.budget_source == "upstream":
            return super().to_json()
        budget: dict[str, Any] = {
            "budget_source": self.budget_source,
            "timeout_seconds": self.timeout_seconds,
            "shard_count": self.shard_count,
            "one_sandbox": self.one_sandbox,
        }
        if self.budget_source == "supplemental-explicit":
            # Frozen reports distinguish a binary without a declaration from a standalone probe.
            for key in ("label", "declaration", "size", "timeout"):
                budget[key] = None
            return budget
        if self.budget_source == "standalone-probe":
            return budget
        raise ValueError(f"unknown budget source {self.budget_source!r}")


@dataclass(frozen=True)
class PlannedShard(JsonModel):
    index: int
    selected: list[str]
    cases: list[str]


@dataclass
class UpstreamPlan(JsonModel):
    target: str
    policy: TargetPolicy
    discovered: list[str]
    shards: list[PlannedShard]
    gtest_filter: str | None = None
    discovery_sha256: str = ""
    empty_compiled: bool = field(default=False, metadata={"json_name": "empty_compiled_target"})


@dataclass(frozen=True)
class UpstreamPolicy:
    frozen: dict[str, Any]
    binaries: list[str]
    targets: dict[str, TargetPolicy]


def load_upstream_policy_file(path: str) -> UpstreamPolicy:
    raw = read_json(path)
    release = str(raw.get("release") or "")
    commit = str(raw.get("commit") or "")
    binaries = [str(x) for x in (raw.get("binary_targets") or [])]
    raw_targets = raw.get("targets") or {}
    source_sha256 = raw.get("source_sha256") or {}
    if not release or not commit or not binaries or not raw_targets or not source_sha256:
        raise ValueError(f"upstream policy {path} is incomplete")
    targets = {str(k): TargetPolicy.from_json(v) for k, v in raw_targets.items()}
    frozen_normalized = dict(raw)
    frozen_normalized["targets"] = {k: v.to_json() for k, v in targets.items()}
    return UpstreamPolicy(frozen=frozen_normalized, binaries=binaries, targets=targets)


def load_upstream_policy(ctx: DeviceContext) -> UpstreamPolicy:
    policy_path = bazel_build_single(ctx, "", "//tests/upstream:policy_json")
    return load_upstream_policy_file(policy_path)


def enabled_case(name: str) -> bool:
    """Report whether GTest executes the case (DISABLED_ suites/tests keep shard indices)."""
    return not any(part.startswith("DISABLED_") for part in _CASE_PARTS_RE.split(name))


def _glob_matches(name: str, patterns: str) -> bool:
    for pattern in patterns.split(":"):
        if not pattern:
            continue
        regex = re.escape(pattern).replace(r"\*", ".*").replace(r"\?", ".")
        if re.fullmatch(regex, name):
            return True
    return False


def matches_gtest_filter(name: str, gtest_filter: str) -> bool:
    """Apply a --gtest_filter expression (positive patterns, optional '-' negative patterns)."""
    if not gtest_filter:
        return True
    if "-" in gtest_filter:
        positive, negative = gtest_filter.split("-", 1)
    else:
        positive, negative = gtest_filter, ""
    if not positive:
        positive = "*"
    return _glob_matches(name, positive) and not _glob_matches(name, negative)


def python_list_digest(cases: Sequence[str]) -> str:
    """SHA-256 of Python's default json.dumps(list(cases))."""
    encoded = json.dumps(list(cases)).encode("ascii")
    return hashlib.sha256(encoded).hexdigest()


def plan_shards(
    target: str,
    policy: TargetPolicy,
    cases: Sequence[str],
    gtest_filter: str = "",
) -> UpstreamPlan:
    """Assign discovered indices round-robin, matching upstream TestIndicesForShard."""
    case_list = list(cases)
    shards: list[PlannedShard] = []
    for index in range(policy.shard_count):
        selected: list[str] = []
        active: list[str] = []
        for pos in range(index, len(case_list), policy.shard_count):
            name = case_list[pos]
            selected.append(name)
            if enabled_case(name) and matches_gtest_filter(name, gtest_filter):
                active.append(name)
        shards.append(PlannedShard(index=index, selected=selected, cases=active))
    return UpstreamPlan(
        target=target,
        policy=policy,
        discovered=case_list,
        shards=shards,
        gtest_filter=gtest_filter or None,
        discovery_sha256=python_list_digest(case_list),
    )
