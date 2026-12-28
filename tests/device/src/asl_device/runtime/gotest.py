"""Go Sentry device unit tests and runsc black-box device test runners."""

from __future__ import annotations

import contextlib
import os

from devtools_common.subprocess_util import shell_quote

from ..core.bazel import (
    bazel_build_outputs,
    bazel_filter_compatible,
    bazel_query,
    run_bazel_test_logged,
)
from ..core.context import DeviceContext, check_exit_code
from ..core.workspace import DeviceWorkspace


def run_runsc_tests(ctx: DeviceContext, *, rootfs: str, run_filter: str) -> None:
    if not rootfs:
        raise ValueError("runsc requires --rootfs")
    log_path = os.path.join(ctx.report, "runsc.log")
    run_bazel_test_logged(
        ctx,
        [
            "--strategy=TestRunner=local",
            "//tests/devtools:devtools_integration_test",
            f"--test_filter={run_filter}",
            "--test_output=streamed",
            "--nocache_test_results",
            "--test_timeout=600",
            "--test_env=PATH",
            "--test_env=HOME",
            f"--test_env=DEVTOOLS_ANDROID_DEVICE={ctx.serial}",
            f"--test_env=DEVTOOLS_ANDROID_CLI={ctx.cli()}",
            f"--test_env=DEVTOOLS_ANDROID_ROOTFS={rootfs}",
        ],
        log_path,
    )


def _run_one_go_test(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    binary: str,
    name: str,
    run_filter: str,
    as_root: bool,
) -> int:
    ws.push(binary, name)
    try:
        argv = [f"./{name}", "-test.count=1"]
        if run_filter:
            argv.extend(["-test.run", run_filter])
        argv = [
            "env",
            f"TMPDIR={ws.dir}",
            f"LD_LIBRARY_PATH={ws.dir}",
            "timeout",
            "600",
            *argv,
        ]
        if as_root:
            argv = ["su", "0", *argv]
        log_path = os.path.join(ctx.report, f"{name}.log")
        with open(log_path, "wb") as log_fh:
            return ws.adb.run(
                ["sh", "-c", f"cd {ws.dir} && {shell_quote(argv)}"],
                stdout=log_fh,
                stderr=log_fh,
            )
    finally:
        with contextlib.suppress(Exception):
            ws.adb.output("shell", "rm", "-f", ws.path(name))


def run_go_tests(ctx: DeviceContext, *, run_filter: str, as_root: bool) -> None:
    candidates = bazel_query(ctx, "kind(go_test, //framework/... + //runtime/...)")
    targets = bazel_filter_compatible(ctx, "android_debug", candidates)
    if not targets:
        raise RuntimeError(
            "no Android-compatible go_test targets found under //framework/... or //runtime/..."
        )
    outputs, _ = bazel_build_outputs(ctx, "android_debug", *targets)
    failed = 0
    with DeviceWorkspace.open(ctx) as ws:
        ws.push_android_libs(ctx, "android_debug", "//bazel/toolchains/ndk:libc++_shared_so")
        for target in targets:
            files = outputs.get(target, [])
            if not files:
                print(f"BUILD FAIL {target}: no output binary")
                failed += 1
                continue
            name = target.removeprefix("//").replace("/", "_").replace(":", "_") + ".test"
            code = _run_one_go_test(ctx, ws, files[0], name, run_filter, as_root)
            if code == 0:
                print(f"ok   {target}")
            else:
                print(f"FAIL {target} (exit {code}); see {name}.log")
                failed += 1
    check_exit_code(1 if failed else 0)
