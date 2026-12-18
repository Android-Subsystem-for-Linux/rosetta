"""Click CLI registrations for upstream baseline, ntsync, and benchmark commands."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any, Protocol, TypeVar

import click

from .bench.cpu import run_cpubench
from .bench.gpu import run_gpubench
from .bench.gpu_gfxbench import GFXBENCH4_DEFAULT_SCENES, GFXBENCH5_DEFAULT_SCENES
from .bench.graphics import run_graphics
from .bench.graphics_compare import GRAPHICS_DEFAULT_CTX, run_graphics_compare
from .bench.net import run_netbench
from .bench.net_parse import NETBENCH_ALL_PATHS
from .core.context import DeviceContext
from .upstream.compare import run_upstream_compare
from .upstream.ntsync import run_ntsync
from .upstream.runner import run_upstream_with_bins

_F = TypeVar("_F", bound=Callable[..., Any])


class OptionDecorator(Protocol):
    def __call__(self, fn: _F) -> _F: ...


def _make_upstream_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command("upstream", help="Run fixed-release gVisor syscall tests through APK and runsc.")
    @common_options
    @click.option("--arch", default="arm64", help="Guest architecture: arm64 or x86_64.")
    @click.option("--jobs", type=int, default=2, help="Concurrent shards: 1 or 2.")
    @click.option("--filter", "gtest_filter", default="", help="GTest filter for diagnostic runs.")
    @click.option(
        "--supplemental-timeout",
        type=int,
        default=0,
        help="Seconds for binaries without an upstream syscall_test declaration.",
    )
    @click.option(
        "--probe",
        is_flag=True,
        default=False,
        help="Run standalone guest programs instead of GTest binaries.",
    )
    @click.option(
        "--bin",
        "bin_dir",
        default="",
        help="Directory of custom guest programs (default: Bazel //tests/upstream targets).",
    )
    @click.option("--probe-timeout", type=int, default=300, help="Seconds per standalone probe.")
    @click.option("--env", "env_vars", multiple=True, help="NAME=VALUE for guest; repeatable.")
    @click.argument("targets", nargs=-1)
    def cmd_upstream(
        serial: str,
        report: str,
        mask: str,
        bazel_config: str | None,
        arch: str,
        jobs: int,
        gtest_filter: str,
        supplemental_timeout: int,
        probe: bool,
        bin_dir: str,
        probe_timeout: int,
        env_vars: tuple[str, ...],
        targets: tuple[str, ...],
    ) -> None:
        ctx = make_ctx("upstream", serial, report, mask, bazel_config)
        run_upstream_with_bins(
            ctx,
            arch=arch,
            jobs=jobs,
            gtest_filter=gtest_filter,
            supplemental_timeout=supplemental_timeout,
            probe=probe,
            bin_dir=bin_dir,
            probe_timeout=probe_timeout,
            env_vars=env_vars,
            targets=targets,
        )

    return cmd_upstream


def _make_upstream_compare_cmd(make_ctx: Callable[..., DeviceContext]) -> click.Command:
    @click.command(
        "upstream-compare",
        help="Check a baseline against a reference run and historical pass sets; no device.",
    )
    @click.option(
        "--bazel-config",
        default=None,
        help="Bazel --config profile for inner builds (e.g. local, rbe).",
    )
    @click.option(
        "--reference-run",
        required=True,
        help="summary.json of the previous complete baseline.",
    )
    @click.option(
        "--pass-sets",
        default="tests/upstream/reference/pass-sets.json",
        help="Historical target pass sets JSON.",
    )
    @click.argument("summary_path")
    def cmd_upstream_compare(
        bazel_config: str | None,
        reference_run: str,
        pass_sets: str,
        summary_path: str,
    ) -> None:
        ctx = make_ctx("upstream-compare", "", "", "", bazel_config, create_report_dir=False)
        run_upstream_compare(
            ctx,
            reference_run=reference_run,
            pass_sets_path=pass_sets,
            summary_path=summary_path,
        )

    return cmd_upstream_compare


def _make_ntsync_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command("ntsync", help="Run Linux ntsync selftests and contract tests through the APK.")
    @common_options
    def cmd_ntsync(serial: str, report: str, mask: str, bazel_config: str | None) -> None:
        ctx = make_ctx("ntsync", serial, report, mask, bazel_config)
        run_ntsync(ctx)

    return cmd_ntsync


def _make_cpubench_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command(
        "cpubench",
        help="Run public CPU benchmarks on native A64, native Box64, and shim Hosted peers.",
    )
    @common_options
    @click.option("--driver", default="", help="hosted-probe executable for shim sides.")
    @click.option("--peer", "peers", multiple=True, help="LABEL=PATH of a hosted_peer; repeatable.")
    @click.option(
        "--side",
        "sides",
        multiple=True,
        help="native, box64, a64:LABEL, or x64:LABEL; repeatable.",
    )
    @click.option(
        "--bench",
        "benchmarks",
        multiple=True,
        help="coremark, scimark2, 7zz, or speedtest1; repeatable.",
    )
    @click.option("--rounds", type=int, default=3, help="Number of rounds.")
    def cmd_cpubench(
        serial: str,
        report: str,
        mask: str,
        bazel_config: str | None,
        driver: str,
        peers: tuple[str, ...],
        sides: tuple[str, ...],
        benchmarks: tuple[str, ...],
        rounds: int,
    ) -> None:
        ctx = make_ctx("cpubench", serial, report, mask, bazel_config)
        run_cpubench(
            ctx,
            driver=driver,
            peers=peers,
            sides=sides,
            benchmarks=benchmarks,
            rounds=rounds,
        )

    return cmd_cpubench


def _make_graphics_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command(
        "graphics",
        help="Run the graphics regression gate natively and in a display container.",
    )
    @common_options
    @click.option("--apk", default="", help="Install this APK before running (preserves data).")
    @click.option("--rounds", type=int, default=1, help="Rounds; odd rounds run guest first.")
    @click.option("--frames", type=int, default=60, help="Frames for core/desktop-gl benchmarks.")
    @click.option("--kms-frames", type=int, default=200, help="Frames for kms_scanout_* cases.")
    @click.option(
        "--contexts",
        type=int,
        default=GRAPHICS_DEFAULT_CTX,
        help="Concurrent independent contexts for context_capacity.",
    )
    @click.option("--image", default="", help="Reuse this existing container image.")
    @click.option("--container", default="", help="Reuse this running display container ID.")
    @click.option("--desktop", default="", help="Optional desktop audit: phosh or plasma.")
    def cmd_graphics(
        serial: str,
        report: str,
        mask: str,
        bazel_config: str | None,
        apk: str,
        rounds: int,
        frames: int,
        kms_frames: int,
        contexts: int,
        image: str,
        container: str,
        desktop: str,
    ) -> None:
        ctx = make_ctx("graphics", serial, report, mask, bazel_config)
        run_graphics(
            ctx,
            apk=apk,
            rounds=rounds,
            frames=frames,
            kms_frames=kms_frames,
            contexts=contexts,
            image=image,
            container=container,
            desktop=desktop,
        )

    return cmd_graphics


def _make_graphics_compare_cmd(make_ctx: Callable[..., DeviceContext]) -> click.Command:
    @click.command(
        "graphics-compare",
        help="Compare baseline and candidate graphics JSONL against regression gates; no device.",
    )
    @click.argument("baseline")
    @click.argument("candidate")
    def cmd_graphics_compare(baseline: str, candidate: str) -> None:
        ctx = make_ctx("graphics-compare", "", "", "", None, create_report_dir=False)
        run_graphics_compare(ctx, baseline, candidate)

    return cmd_graphics_compare


def _make_gpubench_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command(
        "gpubench",
        help="Run GPU benchmarks (GFXBench 4.0, GFXBench 5.0, vkmark) natively and in container.",
    )
    @common_options
    @click.option(
        "--suite",
        default="all",
        help="Benchmark suite: all, gfxbench4, gfxbench5, or vkmark.",
    )
    @click.option(
        "--scenes",
        default=",".join(GFXBENCH4_DEFAULT_SCENES),
        help="Comma-separated GFXBench 4.0 test IDs.",
    )
    @click.option(
        "--scenes5",
        default=",".join(GFXBENCH5_DEFAULT_SCENES),
        help="Comma-separated GFXBench 5.0 test IDs.",
    )
    @click.option(
        "--play-time",
        type=int,
        default=0,
        help="GFXBench 4.0/5.0 play_time override in ms (0 = official 60-64.3s).",
    )
    @click.option(
        "--texture-type",
        default="Auto",
        help="GFXBench texture_type: Auto (ETC2 for 4.0, ASTC for 5.0), ETC2, or ASTC.",
    )
    @click.option("--size", default="800x600", help="vkmark offscreen render resolution WxH.")
    @click.option(
        "--duration",
        type=int,
        default=5,
        help="vkmark per-scene duration in seconds (10 = upstream default).",
    )
    @click.option(
        "--rounds", type=int, default=1, help="Alternating rounds (odd runs guest first)."
    )
    def cmd_gpubench(
        serial: str,
        report: str,
        mask: str,
        bazel_config: str | None,
        suite: str,
        scenes: str,
        scenes5: str,
        play_time: int,
        texture_type: str,
        size: str,
        duration: int,
        rounds: int,
    ) -> None:
        ctx = make_ctx("gpubench", serial, report, mask, bazel_config)
        run_gpubench(
            ctx,
            suite=suite,
            scenes_raw=scenes,
            scenes5_raw=scenes5,
            play_time_ms=play_time,
            texture_type=texture_type,
            size=size,
            duration=duration,
            rounds=rounds,
        )

    return cmd_gpubench


def _make_netbench_cmd(
    common_options: OptionDecorator, make_ctx: Callable[..., DeviceContext]
) -> click.Command:
    @click.command(
        "netbench",
        help="Run network benchmarks (iperf3, netperf) across native, lo, sandbox, and bridge.",
    )
    @common_options
    @click.option(
        "--paths",
        default="all",
        help=f"Comma-separated paths: all or subset of {','.join(NETBENCH_ALL_PATHS)}.",
    )
    @click.option("--duration", type=int, default=5, help="Per-test duration in seconds.")
    @click.option("--crr-duration", type=int, default=3, help="TCP_CRR duration in seconds.")
    @click.option("--rounds", type=int, default=1, help="Number of rounds (median reported).")
    @click.option(
        "--cpu-profile/--no-cpu-profile",
        default=True,
        help="Capture per-process user/sys CPU% during TCP TX.",
    )
    def cmd_netbench(
        serial: str,
        report: str,
        mask: str,
        bazel_config: str | None,
        paths: str,
        duration: int,
        crr_duration: int,
        rounds: int,
        cpu_profile: bool,
    ) -> None:
        ctx = make_ctx("netbench", serial, report, mask, bazel_config)
        run_netbench(
            ctx,
            paths_raw=paths,
            duration=duration,
            crr_duration=crr_duration,
            rounds=rounds,
            cpu_profile=cpu_profile,
        )

    return cmd_netbench


def register_bench_and_upstream_commands(
    group: click.Group,
    common_options: OptionDecorator,
    make_ctx: Callable[..., DeviceContext],
) -> None:
    """Attach upstream, ntsync, and benchmark subcommands to the root Click group."""
    for cmd in (
        _make_upstream_cmd(common_options, make_ctx),
        _make_upstream_compare_cmd(make_ctx),
        _make_ntsync_cmd(common_options, make_ctx),
        _make_cpubench_cmd(common_options, make_ctx),
        _make_graphics_cmd(common_options, make_ctx),
        _make_graphics_compare_cmd(make_ctx),
        _make_gpubench_cmd(common_options, make_ctx),
        _make_netbench_cmd(common_options, make_ctx),
    ):
        group.add_command(cmd)
