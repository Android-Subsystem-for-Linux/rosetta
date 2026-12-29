"""Interop device probes: queue, syscall, execution, and xta64 floating."""

from __future__ import annotations

import os
from collections.abc import Sequence

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.native_runner import NativeRunSpec, PushFile, push_and_run_native
from ..core.stats import copy_file
from .hosted import hosted_once


def _run_interop(
    ctx: DeviceContext,
    peer_target: str,
    driver_target: str,
    flags: Sequence[str],
    *,
    emission: bool,
) -> None:
    peer = bazel_build_single(ctx, "android_release", peer_target)
    driver = bazel_build_single(ctx, "android_release", driver_target)
    push_and_run_native(
        ctx,
        NativeRunSpec(
            files=[PushFile(remote="peer", local=peer), PushFile(remote="probe", local=driver)],
            lib_config="android_release",
            android_libs=(
                "//bazel/toolchains/ndk:libc++_shared_so",
                "//bindings/mimalloc:libmimalloc_so",
                "//bindings/zstd:libzstd_so",
            ),
            build_cmd=lambda ws: [ws.path("probe"), *flags, ws.path("peer")],
            emission=emission,
            mkdir_emit=emission,
        ),
    )


def run_queue(ctx: DeviceContext, *, reuse: str, rounds: int, event: str) -> None:
    _run_interop(
        ctx,
        "//runtime/executor/rust:queue_peer",
        "//tests/hosted/queue-tests/cmd:queue_probe",
        [f"-rounds={rounds}", f"-reuse={reuse}", f"-event={event}"],
        emission=True,
    )


def run_syscall(ctx: DeviceContext) -> None:
    _run_interop(
        ctx,
        "//runtime/executor/rust:syscall_peer",
        "//tests/hosted/syscall-tests/cmd:syscall_probe",
        [],
        emission=False,
    )


def run_execution(ctx: DeviceContext) -> None:
    probe = bazel_build_single(ctx, "", "//runtime/executor/rust:execution_probe")
    rootfs = os.path.join(ctx.report, "guest", "rootfs")
    copy_file(probe, os.path.join(rootfs, "probe"), 0o755)
    hosted_once(ctx, rootfs, "/probe")


def run_floating(ctx: DeviceContext) -> None:
    binary = bazel_build_single(ctx, "", "//guest/xta64/linux:xta64_floating_test")
    libc_path = ctx.resolve_data("guest_libc")
    libraries = os.path.dirname(libc_path)
    rootfs = os.path.join(ctx.report, "rootfs")
    copy_file(binary, os.path.join(rootfs, "xta64_floating_test"), 0o755)
    for name in ("ld-linux-aarch64.so.1", "libc.so.6", "libgcc_s.so.1"):
        copy_file(os.path.join(libraries, name), os.path.join(rootfs, "lib", name), 0o755)
    hosted_once(ctx, rootfs, "/xta64_floating_test")


def run_wine_probe(ctx: DeviceContext) -> None:
    probe = bazel_build_single(ctx, "", "//guest/xta64/wine:wine_probe")
    rootfs = os.path.join(ctx.report, "guest", "rootfs")
    copy_file(probe, os.path.join(rootfs, "wine_probe"), 0o755)
    hosted_once(ctx, rootfs, "/wine_probe")
