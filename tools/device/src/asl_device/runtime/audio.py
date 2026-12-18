"""Android Oboe audio native device test runner."""

from __future__ import annotations

from collections.abc import Sequence

from ..core.bazel import bazel_build_single
from ..core.context import DeviceContext
from ..core.native_runner import NativeRunSpec, PushFile, push_and_run_native


def run_audio_oboe(
    ctx: DeviceContext,
    *,
    binary: str,
    extra_args: Sequence[str],
) -> None:
    if not ctx.serial:
        raise ValueError(f"{ctx.name} requires --serial")
    tests = (
        ctx.path(binary)
        if binary
        else bazel_build_single(
            ctx, "android_release", "//runtime/audio/native:audio_oboe_device_test"
        )
    )
    push_and_run_native(
        ctx,
        NativeRunSpec(
            files=[PushFile(remote="audio-tests", local=tests)],
            lib_config="android_release",
            android_libs=(
                "//bazel/toolchains/ndk:libc++_shared_so",
                "//framework/oboe:liboboe_so",
            ),
            build_cmd=lambda ws: [
                ws.path("audio-tests"),
                "--test-threads=1",
                "--nocapture",
                *extra_args,
            ],
        ),
    )
