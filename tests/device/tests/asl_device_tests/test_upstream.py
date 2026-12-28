"""Tests for upstream policy serialization, GTest parsing, sharding, comparison, and TAP."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from asl_device.upstream.compare import FrozenRun, build_layers, same_json
from asl_device.upstream.ntsync import parse_tap_report
from asl_device.upstream.policy import TargetPolicy, plan_shards
from asl_device.upstream.rootfs import upstream_aux_guest_path, upstream_rootfs_guest_path
from asl_device.upstream.runner import parse_kernel_page_size
from asl_device.upstream.shard import RunReport, ShardReport, TargetReport, apply_gtest_result


def test_fixture_report_preserves_android_json() -> None:
    fixture = json.loads(
        """{
        "target":"pipe_external_test","rc":0,"elapsed_seconds":1,"jobs":2,"peak_active_kernels":1,
        "policy":{"label":"pipe_external_test","declaration":"BUILD","size":"medium","timeout":"moderate",
            "timeout_explicit":false,"timeout_seconds":300,"shard_count":1,"one_sandbox":false,"budget_source":"upstream"},
        "expected":["Pipe.Read"],"completed":["Pipe.Read"],"failed":[],"missing":[],"unexpected":[],
        "duplicates":[],"errors":[],"shards":[],"runs":[{"label":"read","rc":0,"started":["Pipe.Read"],
            "completed":["Pipe.Read"],"failed":[],"exit_completed":[],"cases":["Pipe.Read"],"timings_seconds":{}}]
        }"""
    )
    report = TargetReport.from_json(fixture)
    assert same_json(report.to_json(), fixture)


def test_diagnostic_budget_keeps_frozen_fields() -> None:
    for raw in (
        '{"timeout_seconds":900,"shard_count":1,"one_sandbox":true,"budget_source":"supplemental-explicit","label":null,"declaration":null,"size":null,"timeout":null}',
        '{"timeout_seconds":300,"shard_count":1,"one_sandbox":true,"budget_source":"standalone-probe"}',
    ):
        frozen = json.loads(raw)
        policy = TargetPolicy.from_json(frozen)
        assert same_json(policy.to_json(), frozen)


@pytest.mark.parametrize(
    ("output", "rc", "completed", "failed", "exit_completed"),
    [
        ("[ RUN      ] S.A\n[  FAILED  ] S.A (1 ms)\n", 0, ["S.A"], ["S.A"], []),
        ("[ RUN      ] S.A\nx.cc:3: Failure\n", 0, [], [], []),
        (
            "[ RUN      ] S.A\n[       OK ] S.A (1 ms)\n[ RUN      ] S.B\n",
            0,
            ["S.A", "S.B"],
            [],
            ["S.B"],
        ),
        ("[ RUN      ] S.A\n[  SKIPPED ] S.A (0 ms)\n", 0, ["S.A"], [], []),
    ],
)
def test_gtest_result_judges_only_completed_cases(
    output: str,
    rc: int,
    completed: list[str],
    failed: list[str],
    exit_completed: list[str],
) -> None:
    report = RunReport(label="test", rc=rc)
    apply_gtest_result(report, output)
    assert report.completed == completed
    assert report.failed == failed
    assert report.exit_completed == exit_completed


def test_disabled_cases_keep_shard_index() -> None:
    plan = plan_shards(
        "t",
        TargetPolicy(timeout_seconds=60, shard_count=2, one_sandbox=True, budget_source="upstream"),
        ["S.A", "S.DISABLED_B", "S.C", "S.D"],
        "",
    )
    assert plan.shards[0].cases == ["S.A", "S.C"]
    assert plan.shards[1].selected == ["S.DISABLED_B", "S.D"]
    assert plan.shards[1].cases == ["S.D"]


def test_comparison_protects_bodies_of_failed_targets() -> None:
    policy = TargetPolicy(
        timeout_seconds=60, shard_count=1, one_sandbox=True, budget_source="upstream"
    )
    reference = [
        TargetReport(
            target="t",
            policy=policy,
            rc=1,
            expected=["S.A", "S.B", "S.C"],
            completed=["S.A", "S.B"],
            failed=["S.B"],
            shards=[ShardReport(index=0, timeout_seconds=60, rc=1)],
        )
    ]
    current = [
        TargetReport(
            target="t",
            policy=policy,
            rc=1,
            expected=["S.A", "S.B"],
            completed=["S.A", "S.B"],
            failed=["S.A"],
            shards=[ShardReport(index=0, timeout_seconds=60, rc=1)],
        )
    ]
    bodies = build_layers(reference, current)[2]
    assert bodies.print_verdict() is False
    assert "t::S.A" in bodies.reference
    assert "t::S.A" not in bodies.current
    assert "t::S.B" in bodies.current

    assert build_layers(reference, reference)[2].print_verdict() is True


def test_single_target_run_uses_same_artifacts_and_requires_cli_fingerprint() -> None:
    full = FrozenRun(
        execution_policy={},
        target_policy={
            "ordinary": TargetPolicy(60, 1, True, "upstream"),
            "fixture": TargetPolicy(60, 1, False, "upstream"),
        },
        jobs=2,
        gtest_filter=None,
        kind="upstream",
        targets=["ordinary", "fixture"],
        elf={"ordinary": "one", "fixture": "two"},
        rootfs_inputs={},
        apk="app",
        device="phone",
        arch="arm64",
        test_apk="instrumentation",
        cli="a" * 64,
    )
    single_no_test_apk = FrozenRun(**{**full.__dict__, "test_apk": ""})
    assert full.same_target_inputs(single_no_test_apk, "ordinary") is True
    assert full.same_target_inputs(single_no_test_apk, "fixture") is False

    different_apk = FrozenRun(**{**full.__dict__, "apk": "different"})
    assert full.same_target_inputs(different_apk, "ordinary") is False

    old_no_cli = FrozenRun(**{**full.__dict__, "cli": ""})
    assert full.same_target_inputs(old_no_cli, "ordinary") is False
    assert full.same_target_inputs(full, "ordinary") is True


def test_upstream_rootfs_and_aux_guest_paths() -> None:
    assert (
        upstream_rootfs_guest_path(
            "arm64",
            "/cache/external/+deb_packages+upstream_rootfs_arm64/lib/aarch64-linux-gnu/libc++.so.1",
        )
        == "lib/aarch64-linux-gnu/libc++.so.1"
    )
    assert (
        upstream_rootfs_guest_path(
            "x86_64",
            "/cache/external/+deb_packages+upstream_rootfs_x86_64/lib64/ld-linux-x86-64.so.2",
        )
        == "lib64/ld-linux-x86-64.so.2"
    )
    with pytest.raises(ValueError, match="cannot derive guest rootfs path"):
        upstream_rootfs_guest_path("arm64", "/unrelated/path/libc.so.6")

    assert upstream_aux_guest_path("test_app") == "_main/test/cmd/test_app/test_app"
    assert upstream_aux_guest_path("rseq") == "_main/test/syscalls/linux/rseq/rseq"
    assert (
        upstream_aux_guest_path("exec_basic_workload")
        == "_main/test/syscalls/linux/exec_basic_workload"
    )


def test_parse_tap_report(tmp_path: Path) -> None:
    src = tmp_path / "ntsync.c"
    src.write_text("TEST(sem_basic) {}\nTEST(mutex_owner) {}\n", encoding="utf-8")
    log = tmp_path / "output.log"
    log.write_text("ok 1 global.sem_basic\nok 2 global.mutex_owner # SKIP hw\n", encoding="utf-8")
    report, ok = parse_tap_report(str(src), str(log))
    assert ok is True
    assert report.expected == ["global.sem_basic", "global.mutex_owner"]
    assert report.skipped == ["global.mutex_owner"]


def test_parse_kernel_page_size() -> None:
    assert parse_kernel_page_size("Size: 16 kB\nKernelPageSize:        4 kB\n") == 4096
    assert parse_kernel_page_size("Size: 16 kB\nKernelPageSize:       16 kB\n") == 16384
    with pytest.raises(RuntimeError, match="unsupported device host page size"):
        parse_kernel_page_size("KernelPageSize:       64 kB\n")
    with pytest.raises(RuntimeError, match="cannot determine device KernelPageSize"):
        parse_kernel_page_size("Size: 16 kB\n")
