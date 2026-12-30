"""Shim unit test and multi-core TSO litmus device runners."""

from __future__ import annotations

import os
import re
from collections.abc import Sequence
from pathlib import Path
from typing import Any

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.native_runner import NativeRunSpec, PushFile, push_and_run_native
from ..core.stats import write_json

_SHIM_UNIT_TEST_TARGET = "//runtime/executor/rust:shim_unit_test"
_SHIM_ANDROID_LIBS: tuple[str, ...] = (
    "//bazel/toolchains/ndk:libc++_shared_so",
    "//bindings/mimalloc:libmimalloc_so",
    "//bindings/zstd:libzstd_so",
)
TSO_LITMUS_DEFAULT_ROUNDS = 20_000
TSO_LITMUS_DEFAULT_FILTER = "runtime::tests::x64_ordering::"
_LITMUS_LINE_RE = re.compile(
    r"^x64\s+(?P<scenario>.+?):\s+(?P<rounds>\d+)\s+rounds,\s+forbidden=(?P<forbidden>\d+)\s*$"
)


def parse_tso_litmus_log(
    log_text: str, *, expected_rounds: int | None = None
) -> list[dict[str, Any]]:
    """Parse `x64 <scenario>: <rounds> rounds, forbidden=<n>` lines emitted by x64_ordering.rs."""
    scenarios: list[dict[str, Any]] = []
    for line in log_text.splitlines():
        match = _LITMUS_LINE_RE.match(line.strip())
        if match is None:
            continue
        rounds = int(match.group("rounds"))
        forbidden = int(match.group("forbidden"))
        scenario = match.group("scenario").strip()
        if expected_rounds is not None and rounds != expected_rounds:
            raise RuntimeError(
                f"tso-litmus scenario {scenario!r} ran {rounds} rounds, expected {expected_rounds}"
            )
        scenarios.append({"scenario": scenario, "rounds": rounds, "forbidden": forbidden})
    if not scenarios:
        raise RuntimeError(
            "tso-litmus produced no `x64 <scenario>: <rounds> rounds, forbidden=<n>` lines"
        )
    return scenarios


def _validate_multicore_mask(mask: str) -> None:
    if mask and int(mask, 16).bit_count() < 2:
        raise ValueError(
            f"tso-litmus requires at least 2 CPU cores; single-core --mask {mask!r} "
            "cannot observe multi-core memory reordering"
        )


def run_shim(
    ctx: DeviceContext,
    *,
    release: bool,
    binary: str,
    emission: bool,
    env_vars: Sequence[str],
    extra_args: Sequence[str],
) -> None:
    cfg = "android_release" if release else "android_debug"
    env_list = list(env_vars)
    tests = ctx.path(binary) if binary else bazel_build_single(ctx, cfg, _SHIM_UNIT_TEST_TARGET)
    push_and_run_native(
        ctx,
        NativeRunSpec(
            files=[PushFile(remote="tests", local=tests)],
            lib_config=cfg,
            android_libs=_SHIM_ANDROID_LIBS,
            env=env_list,
            build_cmd=lambda ws: [
                ws.path("tests"),
                "--test-threads=1",
                "--nocapture",
                *extra_args,
            ],
            emission=emission,
            warn_emit_err=True,
        ),
    )


def run_tso_litmus(
    ctx: DeviceContext,
    *,
    rounds: int,
    release: bool,
    binary: str,
    test_filter: str,
    env_vars: Sequence[str],
) -> None:
    """Run multi-core x64 TSO litmus tests (`x64_ordering.rs`) on device and verify zero reorderings."""
    _validate_multicore_mask(ctx.mask)
    for pair in env_vars:
        if pair.split("=", 1)[0] == "SHIM_ORDERING_ROUNDS":
            raise ValueError("pass --rounds instead of --env SHIM_ORDERING_ROUNDS=...")
    cfg = "android_release" if release else "android_debug"
    tests = ctx.path(binary) if binary else bazel_build_single(ctx, cfg, _SHIM_UNIT_TEST_TARGET)
    env_list = [f"SHIM_ORDERING_ROUNDS={rounds}", *env_vars]
    push_and_run_native(
        ctx,
        NativeRunSpec(
            files=[PushFile(remote="tests", local=tests)],
            lib_config=cfg,
            android_libs=_SHIM_ANDROID_LIBS,
            env=env_list,
            build_cmd=lambda ws: [
                ws.path("tests"),
                "--test-threads=1",
                "--nocapture",
                test_filter,
            ],
            emission=False,
        ),
    )
    log_path = Path(ctx.report, "device.log")
    log_text = log_path.read_text(encoding="utf-8", errors="replace") if log_path.is_file() else ""
    scenarios = parse_tso_litmus_log(log_text, expected_rounds=rounds)
    violations = [item for item in scenarios if item["forbidden"] != 0]
    summary = {
        "rounds": rounds,
        "filter": test_filter,
        "profile": cfg,
        "mask": ctx.mask,
        "total_scenarios": len(scenarios),
        "all_zero_forbidden": not violations,
        "scenarios": scenarios,
    }
    write_json(os.path.join(ctx.report, "summary.json"), summary)
    for item in scenarios:
        print(
            f"TSO litmus {item['scenario']}: {item['rounds']} rounds, forbidden={item['forbidden']}"
        )
    if violations:
        names = ", ".join(str(item["scenario"]) for item in violations)
        raise RuntimeError(f"tso-litmus detected forbidden reorderings in: {names}")
