"""Hosted Sentry + decorfs + shim executor device session and CLI entry point."""

from __future__ import annotations

import contextlib
import os
import sys
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path
from types import TracebackType

from devtools_common.duration import format_go_duration

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext, check_exit_code
from ..core.native_runner import retrieve_emission
from ..core.rootfs import write_tar_file
from ..core.workspace import DeviceWorkspace


@dataclass
class HostedRun:
    argv: list[str]
    prefix: str = ""
    data: str = "data"
    environment: list[str] = field(default_factory=list)
    timeout_sec: float = 0.0
    extra: list[str] = field(default_factory=list)


class HostedSession:
    """Device directory holding hosted_peer, hosted-probe, and an unpacked rootfs."""

    def __init__(self, ctx: DeviceContext, ws: DeviceWorkspace) -> None:
        self.ctx = ctx
        self.ws = ws

    def __enter__(self) -> HostedSession:
        return self

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        _exc: BaseException | None,
        _tb: TracebackType | None,
    ) -> None:
        self.close()

    def close(self) -> None:
        self.ws.close()

    def run(self, report: str, spec: HostedRun) -> int:
        ws = self.ws
        argv = [
            ws.path("hosted-probe"),
            "-peer",
            ws.path("hosted_peer"),
            "-rootfs",
            ws.path("rootfs"),
            "-data-dir",
            ws.path(spec.data),
            "-result",
            ws.path(spec.prefix + "result.json"),
            "-log",
            ws.path(spec.prefix + "hosted.log"),
            "-stdout",
            ws.path(spec.prefix + "guest.stdout"),
            "-stderr",
            ws.path(spec.prefix + "guest.stderr"),
        ]
        for value in spec.environment:
            argv.extend(["-env", value])
        if spec.timeout_sec > 0:
            argv.extend(["-timeout", format_go_duration(spec.timeout_sec)])
        argv.extend(spec.extra)
        argv.append("--")
        argv.extend(spec.argv)
        argv = self.ctx.taskset(argv)
        full_argv = ["env", f"LD_LIBRARY_PATH={ws.dir}", *spec.environment, *argv]

        os.makedirs(report, exist_ok=True)
        ws.adb.output("shell", "mkdir", "-p", ws.path(spec.data))
        with open(os.path.join(report, f"{spec.prefix}adb.log"), "wb") as adb_log:
            code = ws.adb.run(full_argv, stdout=adb_log, stderr=adb_log)

        for name in ("result.json", "hosted.log", "guest.stdout", "guest.stderr"):
            # A driver that fails early leaves some of these unwritten.
            with contextlib.suppress(Exception):
                ws.pull(spec.prefix + name, os.path.join(report, spec.prefix + name))
        for name in ("hosted.log", "result.json"):
            p = Path(report, spec.prefix + name)
            if p.is_file():
                sys.stdout.buffer.write(p.read_bytes())
                sys.stdout.buffer.flush()
        print(f"{spec.prefix}exit={code}")
        return code


def _unpack_hosted(
    ctx: DeviceContext,
    ws: DeviceWorkspace,
    peer: str,
    driver: str,
    rootfs: str,
) -> None:
    uid, gid = ws.adb.owner()
    archive = os.path.join(ctx.report, "rootfs.tar")
    write_tar_file(archive, uid, gid, lambda b: b.add_tree(rootfs))
    try:
        for remote, local in (
            ("hosted_peer", peer),
            ("hosted-probe", driver),
            ("rootfs.tar", archive),
        ):
            ws.push(local, remote)
        ws.push_android_libs(
            ctx,
            "android_release",
            "//bazel/toolchains/ndk:libc++_shared_so",
            "//bindings/mimalloc:libmimalloc_so",
            "//bindings/zstd:libzstd_so",
        )
        ws.adb.output(
            "shell",
            f"cd {ws.dir} && mkdir -p rootfs && tar -xpf rootfs.tar -C rootfs && rm rootfs.tar",
        )
    finally:
        if os.path.exists(archive):
            os.remove(archive)


def prepare_hosted(
    ctx: DeviceContext,
    rootfs: str,
    *,
    remote_dir: str = "",
    emission: bool = False,
) -> HostedSession:
    peer_target = (
        "//runtime/executor/rust:hosted_peer_emission"
        if emission
        else "//runtime/executor/rust:hosted_peer"
    )
    peer = bazel_build_single(ctx, "android_release", peer_target)
    driver = bazel_build_single(
        ctx, "android_release", "//tests/hosted/hosted-tests/cmd:hosted_probe"
    )
    ctx.record_digests(peer, driver)
    ws = DeviceWorkspace.reuse(ctx, remote_dir) if remote_dir else DeviceWorkspace.open(ctx)
    try:
        _unpack_hosted(ctx, ws, peer, driver, rootfs)
    except Exception:
        ws.close()
        raise
    return HostedSession(ctx, ws)


def hosted_once(ctx: DeviceContext, rootfs: str, *argv: str) -> None:
    with prepare_hosted(ctx, rootfs) as session:
        code = session.run(ctx.report, HostedRun(data="data", argv=list(argv)))
    check_exit_code(code)


def run_hosted(
    ctx: DeviceContext,
    *,
    rootfs: str,
    remote_dir: str,
    timeout_sec: float,
    checkpoint_sec: float,
    emission: bool,
    env_vars: Sequence[str],
    argv: Sequence[str],
) -> None:
    if not rootfs or not argv:
        raise ValueError("hosted requires --rootfs and a guest command after `--`")
    environment = list(env_vars)
    with prepare_hosted(ctx, ctx.path(rootfs), remote_dir=remote_dir, emission=emission) as session:
        if emission:
            environment.append(f"SHIM_EMIT_DIR={session.ws.path('emission')}")
        spec = HostedRun(
            data="data",
            environment=environment,
            timeout_sec=timeout_sec,
            argv=list(argv),
        )
        if checkpoint_sec > 0:
            spec.extra = [
                "-checkpoint",
                session.ws.path("checkpoint"),
                "-checkpoint-after",
                format_go_duration(checkpoint_sec),
            ]
        code = session.run(ctx.report, spec)
        if code == 0 and checkpoint_sec > 0:
            spec.prefix = "restore-"
            spec.extra = ["-restore", session.ws.path("checkpoint")]
            code = session.run(ctx.report, spec)
        if emission:
            retrieve_emission(ctx, session.ws, inspect=False)
    check_exit_code(code)
