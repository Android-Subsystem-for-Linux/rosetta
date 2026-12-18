"""Click CLI exposing device operations, runtime tests, x64 suites, and benchmarks."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any, TypeVar

import click

from .cli_bench import register_bench_and_upstream_commands
from .core.context import DeviceContext, parse_duration_seconds
from .ops.install import run_baseline_profile, run_install
from .ops.instrument import run_instrument
from .runtime.audio import run_audio_oboe
from .runtime.gotest import run_go_tests, run_runsc_tests
from .runtime.hosted import run_hosted
from .runtime.interop import run_execution, run_floating, run_queue, run_syscall
from .runtime.shim import run_shim
from .x64.box64 import run_box64, run_box64_suite
from .x64.inputs import run_x64_inputs

_F = TypeVar("_F", bound=Callable[..., Any])


def _common_options(fn: _F) -> _F:
    """Attach shared --serial, --report, --mask, and --bazel-config options."""
    decorators: list[Callable[[Any], Any]] = [
        click.option(
            "--bazel-config",
            default=None,
            help="Bazel --config profile for inner builds (e.g. local, rbe).",
        ),
        click.option("--mask", default="", help="Hexadecimal CPU affinity mask for taskset."),
        click.option(
            "--report",
            default="",
            help="Report directory (default tests/build/reports/COMMAND-TIME).",
        ),
        click.option("--serial", default="", help="ADB device serial (default $ANDROID_SERIAL)."),
    ]
    wrapped: Any = fn
    for dec in decorators:
        wrapped = dec(wrapped)
    return wrapped  # type: ignore[no-any-return]


def _make_ctx(
    name: str,
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    *,
    create_report_dir: bool = True,
) -> DeviceContext:
    return DeviceContext.create(
        name,
        serial=serial,
        report=report,
        mask=mask,
        bazel_config=bazel_config,
        create_report_dir=create_report_dir,
    )


@click.group(
    context_settings={"help_option_names": ["-h", "--help"]},
    help=(
        "Build device test inputs via Bazel and run them on an Android device over adb.\n\n"
        "Invoke via `bazel run //tools/device -- COMMAND [OPTIONS]`."
    ),
)
def cli() -> None:
    pass


@cli.command("audio-oboe", help="Run the Android Oboe output tests on a device.")
@_common_options
@click.option("--binary", default="", help="Use an already built Android audio test executable.")
@click.argument("extra_args", nargs=-1, type=click.UNPROCESSED)
def cmd_audio_oboe(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    binary: str,
    extra_args: tuple[str, ...],
) -> None:
    ctx = _make_ctx("audio-oboe", serial, report, mask, bazel_config)
    run_audio_oboe(ctx, binary=binary, extra_args=extra_args)


@cli.command("shim", help="Run shim library unit tests on the device.")
@_common_options
@click.option("--release", is_flag=True, default=False, help="Build tests with release profile.")
@click.option("--binary", default="", help="Run an already built test executable.")
@click.option(
    "--emission/--no-emission",
    default=True,
    help="Capture SHIM_EMIT_DIR artifacts and decode them with NDK LLVM.",
)
@click.option("--env", "env_vars", multiple=True, help="NAME=VALUE for test process; repeatable.")
@click.argument("extra_args", nargs=-1, type=click.UNPROCESSED)
def cmd_shim(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    release: bool,
    binary: str,
    emission: bool,
    env_vars: tuple[str, ...],
    extra_args: tuple[str, ...],
) -> None:
    ctx = _make_ctx("shim", serial, report, mask, bazel_config)
    run_shim(
        ctx,
        release=release,
        binary=binary,
        emission=emission,
        env_vars=env_vars,
        extra_args=extra_args,
    )


@cli.command("hosted", help="Run a guest rootfs program through Go Sentry and the shim executor.")
@_common_options
@click.option("--rootfs", required=True, help="Ordinary guest rootfs directory prepared by caller.")
@click.option(
    "--remote-dir",
    default="",
    help="Reuse and keep this /data/local/tmp directory, including Sentry data.",
)
@click.option(
    "--timeout",
    "timeout_raw",
    default="0",
    help="Child cancellation and guest wait deadline (e.g. 60s, 2m).",
)
@click.option(
    "--checkpoint",
    "checkpoint_raw",
    default="0",
    help="Checkpoint after this delay, then restore in a new driver (e.g. 5s).",
)
@click.option(
    "--emission/--no-emission",
    default=False,
    help="Build the emission feature and keep captured artifacts.",
)
@click.option("--env", "env_vars", multiple=True, help="Guest NAME=VALUE; repeatable.")
@click.argument("argv", nargs=-1, required=True, type=click.UNPROCESSED)
def cmd_hosted(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    rootfs: str,
    remote_dir: str,
    timeout_raw: str,
    checkpoint_raw: str,
    emission: bool,
    env_vars: tuple[str, ...],
    argv: tuple[str, ...],
) -> None:
    ctx = _make_ctx("hosted", serial, report, mask, bazel_config)
    run_hosted(
        ctx,
        rootfs=rootfs,
        remote_dir=remote_dir,
        timeout_sec=parse_duration_seconds(timeout_raw),
        checkpoint_sec=parse_duration_seconds(checkpoint_raw),
        emission=emission,
        env_vars=env_vars,
        argv=argv,
    )


@cli.command("queue", help="Run the Go context queue against the Rust queue peer.")
@_common_options
@click.option(
    "--reuse",
    default="released",
    help="released: detached across slots; state: reusing slot 0; affine: affine handover.",
)
@click.option(
    "--rounds",
    type=int,
    default=16390,
    help="Producer/resume count; 16390 crosses the uint32 ticket wrap.",
)
@click.option("--event", default="syscall", help="syscall, read, write, or interrupt.")
def cmd_queue(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    reuse: str,
    rounds: int,
    event: str,
) -> None:
    ctx = _make_ctx("queue", serial, report, mask, bazel_config)
    run_queue(ctx, reuse=reuse, rounds=rounds, event=event)


@cli.command("syscall", help="Run the Go syscall thread against the Rust syscall peer.")
@_common_options
def cmd_syscall(serial: str, report: str, mask: str, bazel_config: str | None) -> None:
    ctx = _make_ctx("syscall", serial, report, mask, bazel_config)
    run_syscall(ctx)


@cli.command("execution", help="Run the /dev/shim execution entry through a static A64 guest.")
@_common_options
def cmd_execution(serial: str, report: str, mask: str, bazel_config: str | None) -> None:
    ctx = _make_ctx("execution", serial, report, mask, bazel_config)
    run_execution(ctx)


@cli.command("floating", help="Run the xta64 x87/MMX conversion probe.")
@_common_options
def cmd_floating(serial: str, report: str, mask: str, bazel_config: str | None) -> None:
    ctx = _make_ctx("floating", serial, report, mask, bazel_config)
    run_floating(ctx)


@cli.command("x64-inputs", help="Build the xta64 loader and raw x64 guest programs into a rootfs.")
@_common_options
@click.option("--output", default="tests/build/xta64", help="Directory that receives rootfs/.")
@click.option(
    "--official",
    is_flag=True,
    default=False,
    help="Include @box64_src//:official_tests_manifest programs and x64lib.",
)
@click.option(
    "--manifest",
    default="",
    help="Custom Box64 manifest JSON; also copies its test programs and x64lib.",
)
def cmd_x64_inputs(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    output: str,
    official: bool,
    manifest: str,
) -> None:
    ctx = _make_ctx("x64-inputs", serial, report, mask, bazel_config)
    run_x64_inputs(ctx, output=output, official=official, manifest=manifest)


@cli.command("box64", help="Run the official Box64 tests through the installed APK and runsc.")
@_common_options
@click.option(
    "--list",
    "list_only",
    is_flag=True,
    default=False,
    help="Only write manifest.json; no device.",
)
def cmd_box64(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    list_only: bool,
) -> None:
    ctx = _make_ctx("box64", serial, report, mask, bazel_config)
    run_box64(ctx, list_only=list_only)


@cli.command("box64-suite", help="Run official Box64 manifest tests through hosted runs.")
@_common_options
@click.option("--rootfs", required=True, help="Rootfs from x64-inputs --official.")
@click.option(
    "--manifest",
    default="",
    help="Optional Box64 manifest JSON (default @box64_src//:official_tests_manifest).",
)
@click.option("--timeout", "timeout_raw", default="2m", help="Per-test driver deadline.")
def cmd_box64_suite(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    rootfs: str,
    manifest: str,
    timeout_raw: str,
) -> None:
    ctx = _make_ctx("box64-suite", serial, report, mask, bazel_config)
    run_box64_suite(
        ctx,
        rootfs=rootfs,
        manifest=manifest,
        timeout_sec=parse_duration_seconds(timeout_raw),
    )


@cli.command("go", help="Run core Go package tests on the device.")
@_common_options
@click.option("--run", "run_filter", default="", help="go test -run expression.")
@click.option(
    "--root",
    "as_root",
    is_flag=True,
    default=False,
    help="Run as root through `su 0` (userdebug devices).",
)
def cmd_go(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    run_filter: str,
    as_root: bool,
) -> None:
    ctx = _make_ctx("go", serial, report, mask, bazel_config)
    run_go_tests(ctx, run_filter=run_filter, as_root=as_root)


@cli.command("runsc", help="Run host devtools/runsc integration tests against the installed APK.")
@_common_options
@click.option("--rootfs", required=True, help="Existing Android rootfs with /bin/busybox.")
@click.option(
    "--run",
    "run_filter",
    default="^TestAndroid",
    help="go test -run expression for black-box tests in tests/devtools.",
)
def cmd_runsc(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    rootfs: str,
    run_filter: str,
) -> None:
    ctx = _make_ctx("runsc", serial, report, mask, bazel_config)
    run_runsc_tests(ctx, rootfs=rootfs, run_filter=run_filter)


@cli.command("install", help="Build and install debug/release APK (and optional test APK).")
@_common_options
@click.option(
    "--release",
    is_flag=True,
    default=False,
    help="Build and install //app:rosetta_release instead of //app:rosetta_debug.",
)
@click.option(
    "--test",
    "with_test",
    is_flag=True,
    default=False,
    help="Also build and install //app:rosetta_android_test.",
)
def cmd_install(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    release: bool,
    with_test: bool,
) -> None:
    ctx = _make_ctx("install", serial, report, mask, bazel_config)
    run_install(ctx, release=release, with_test=with_test)


@cli.command(
    "baseline-profile",
    help="Collect ART Baseline & Startup Profiles into app/profiles/ on a connected device.",
)
@_common_options
def cmd_baseline_profile(serial: str, report: str, mask: str, bazel_config: str | None) -> None:
    ctx = _make_ctx("baseline-profile", serial, report, mask, bazel_config)
    run_baseline_profile(ctx)


@cli.command("instrument", help="Run a JUnit class or method from the installed Android test APK.")
@_common_options
@click.argument("target_class")
def cmd_instrument(
    serial: str,
    report: str,
    mask: str,
    bazel_config: str | None,
    target_class: str,
) -> None:
    ctx = _make_ctx("instrument", serial, report, mask, bazel_config)
    run_instrument(ctx, target_class)


register_bench_and_upstream_commands(cli, _common_options, _make_ctx)
