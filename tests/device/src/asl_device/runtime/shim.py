"""Shim unit test device runner with optional SHIM_EMIT_DIR LLVM inspection."""

from __future__ import annotations

from collections.abc import Sequence

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.native_runner import NativeRunSpec, PushFile, push_and_run_native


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
    tests = (
        ctx.path(binary)
        if binary
        else bazel_build_single(ctx, cfg, "//runtime/executor/rust:shim_unit_test")
    )
    push_and_run_native(
        ctx,
        NativeRunSpec(
            files=[PushFile(remote="tests", local=tests)],
            lib_config=cfg,
            android_libs=(
                "//bazel/toolchains/ndk:libc++_shared_so",
                "//bindings/mimalloc:libmimalloc_so",
                "//bindings/zstd:libzstd_so",
            ),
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
