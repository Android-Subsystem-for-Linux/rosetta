"""Upstream execution policy manifest, GTest filtering, shard planning, and list digest."""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.stats import read_json

_CASE_PARTS_RE = re.compile(r"[./]")


@dataclass(frozen=True)
class TargetPolicy:
    timeout_seconds: int
    shard_count: int
    one_sandbox: bool
    budget_source: str
    label: str = ""
    declaration: str = ""
    size: str = ""
    timeout: str = ""
    timeout_explicit: bool = False

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> TargetPolicy:
        return cls(
            label=str(data.get("label") or ""),
            declaration=str(data.get("declaration") or ""),
            size=str(data.get("size") or ""),
            timeout=str(data.get("timeout") or ""),
            timeout_explicit=bool(data.get("timeout_explicit", False)),
            timeout_seconds=int(data.get("timeout_seconds", 0)),
            shard_count=int(data.get("shard_count", 0)),
            one_sandbox=bool(data.get("one_sandbox", False)),
            budget_source=str(data.get("budget_source") or ""),
        )

    def to_json(self) -> dict[str, Any]:
        if self.budget_source == "upstream":
            out: dict[str, Any] = {}
            if self.label:
                out["label"] = self.label
            if self.declaration:
                out["declaration"] = self.declaration
            if self.size:
                out["size"] = self.size
            if self.timeout:
                out["timeout"] = self.timeout
            out["timeout_explicit"] = self.timeout_explicit
            out["timeout_seconds"] = self.timeout_seconds
            out["shard_count"] = self.shard_count
            out["one_sandbox"] = self.one_sandbox
            out["budget_source"] = self.budget_source
            return out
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
class PlannedShard:
    index: int
    selected: list[str]
    cases: list[str]

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> PlannedShard:
        return cls(
            index=int(data.get("index", 0)),
            selected=[str(x) for x in (data.get("selected") or [])],
            cases=[str(x) for x in (data.get("cases") or [])],
        )

    def to_json(self) -> dict[str, Any]:
        return {
            "index": self.index,
            "selected": list(self.selected),
            "cases": list(self.cases),
        }


@dataclass
class UpstreamPlan:
    target: str
    policy: TargetPolicy
    discovered: list[str]
    shards: list[PlannedShard]
    gtest_filter: str | None = None
    discovery_sha256: str = ""
    empty_compiled: bool = False

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> UpstreamPlan:
        gf = data.get("gtest_filter")
        return cls(
            target=str(data.get("target") or ""),
            policy=TargetPolicy.from_json(data.get("policy") or {}),
            discovered=[str(x) for x in (data.get("discovered") or [])],
            shards=[PlannedShard.from_json(s) for s in (data.get("shards") or [])],
            gtest_filter=str(gf) if gf is not None else None,
            discovery_sha256=str(data.get("discovery_sha256") or ""),
            empty_compiled=bool(data.get("empty_compiled_target", False)),
        )

    def to_json(self) -> dict[str, Any]:
        return {
            "target": self.target,
            "policy": self.policy.to_json(),
            "discovered": list(self.discovered),
            "shards": [s.to_json() for s in self.shards],
            "gtest_filter": self.gtest_filter,
            "discovery_sha256": self.discovery_sha256,
            "empty_compiled_target": self.empty_compiled,
        }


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
