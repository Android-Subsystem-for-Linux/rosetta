"""Click CLI exposing device operations, runtime tests, x64 suites, and benchmarks."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from typing import Any

import click

from .bench.cpu import CPUBENCH_RUNS, run_cpubench
from .bench.gpu import run_gpubench
from .bench.gpu_gfxbench import GFXBENCH4_DEFAULT_SCENES, GFXBENCH5_DEFAULT_SCENES
from .bench.graphics import run_graphics
from .bench.graphics_compare import GRAPHICS_DEFAULT_CTX, run_graphics_compare
from .bench.net import run_netbench
from .bench.net_parse import NETBENCH_ALL_PATHS
from .cli_types import CsvChoice, DurationSeconds, EnvPair
from .core.context import DeviceContext
from .ops.install import (
    SPLIT_FEATURES,
    parse_install_features,
    run_baseline_profile,
    run_install,
)
from .ops.instrument import run_instrument
from .runtime.audio import run_audio_oboe
from .runtime.gotest import run_go_tests, run_runsc_tests
from .runtime.hosted import run_hosted
from .runtime.inference import run_inference
from .runtime.interop import run_execution, run_floating, run_queue, run_syscall, run_wine_probe
from .runtime.shim import run_shim
from .runtime.wine import WINE_IMAGE_DEFAULT, run_wine
from .upstream.compare import run_upstream_compare
from .upstream.ntsync import run_ntsync
from .upstream.runner import run_upstream_with_bins
from .x64.box64 import run_box64, run_box64_suite
from .x64.inputs import run_x64_inputs

_DURATION = DurationSeconds()
_ENV_PAIR = EnvPair()
_POS_INT = click.IntRange(min=1)
_NONNEG_INT = click.IntRange(min=0)


def _common_params(*, require_serial: bool = False) -> list[click.Parameter]:
    return [
        click.Option(
            ["--serial"],
            default=None if require_serial else "",
            required=require_serial,
            envvar="ANDROID_SERIAL",
            help="ADB device serial (default $ANDROID_SERIAL).",
        ),
        click.Option(
            ["--report"],
            default="",
            help="Report directory (default tests/build/reports/COMMAND-TIME).",
        ),
        click.Option(["--mask"], default="", help="Hexadecimal CPU affinity mask for taskset."),
        _bazel_config_option(),
    ]


def _bazel_config_option() -> click.Option:
    return click.Option(
        ["--bazel-config"],
        default=None,
        help="Bazel --config profile for inner builds (e.g. local, rbe).",
    )


@click.group(
    context_settings={"help_option_names": ["-h", "--help"]},
    help=(
        "Build device test inputs via Bazel and run them on an Android device over adb.\n\n"
        "Invoke via `bazel run //tests/device -- COMMAND [OPTIONS]`."
    ),
)
def cli() -> None:
    pass


def _register(
    name: str,
    help_text: str,
    handler: Callable[..., None],
    params: Sequence[click.Parameter] = (),
    *,
    common: bool = True,
    bazel_config_only: bool = False,
    create_report_dir: bool = True,
    require_serial: bool = False,
) -> None:
    def _callback(**kwargs: Any) -> None:
        raw_serial = kwargs.pop("serial", None)
        serial = "" if raw_serial is None else str(raw_serial)
        if require_serial and not serial.strip():
            raise click.UsageError(f"{name} requires --serial (or $ANDROID_SERIAL)")
        report = str(kwargs.pop("report", ""))
        mask = str(kwargs.pop("mask", ""))
        bazel_config: str | None = kwargs.pop("bazel_config", None)
        ctx = DeviceContext.create(
            name,
            serial=serial,
            report=report,
            mask=mask,
            bazel_config=bazel_config,
            create_report_dir=create_report_dir,
        )
        handler(ctx, **kwargs)

    all_params: list[click.Parameter] = []
    if common:
        all_params.extend(_common_params(require_serial=require_serial))
    elif bazel_config_only:
        all_params.append(_bazel_config_option())
    all_params.extend(params)
    cli.add_command(click.Command(name=name, help=help_text, params=all_params, callback=_callback))


def _opt(*decls: str, **kwargs: Any) -> click.Option:
    return click.Option(list(decls), **kwargs)


def _arg(name: str, **kwargs: Any) -> click.Argument:
    return click.Argument([name], **kwargs)


def _register_runtime_commands() -> None:
    _register(
        "audio-oboe",
        "Run the Android Oboe output tests on a device.",
        run_audio_oboe,
        [
            _opt("--binary", default="", help="Use an already built Android audio test binary."),
            _arg("extra_args", nargs=-1, type=click.UNPROCESSED),
        ],
        require_serial=True,
    )
    _register(
        "shim",
        "Run shim library unit tests on the device.",
        run_shim,
        [
            _opt(
                "--release", is_flag=True, default=False, help="Build tests with release profile."
            ),
            _opt("--binary", default="", help="Run an already built test executable."),
            _opt(
                "--emission/--no-emission",
                default=True,
                help="Capture SHIM_EMIT_DIR artifacts and decode them with NDK LLVM.",
            ),
            _opt(
                "--env",
                "env_vars",
                type=_ENV_PAIR,
                multiple=True,
                help="NAME=VALUE for test process; repeatable.",
            ),
            _arg("extra_args", nargs=-1, type=click.UNPROCESSED),
        ],
    )
    _register(
        "hosted",
        "Run a guest rootfs program through Go Sentry and the shim executor.",
        run_hosted,
        [
            _opt(
                "--rootfs",
                required=True,
                help="Ordinary guest rootfs directory prepared by caller.",
            ),
            _opt(
                "--remote-dir",
                default="",
                help="Reuse and keep this /data/local/tmp directory, including Sentry data.",
            ),
            _opt(
                "--timeout",
                "timeout_sec",
                type=_DURATION,
                default=0.0,
                help="Child cancellation and guest wait deadline (e.g. 60s, 2m).",
            ),
            _opt(
                "--checkpoint",
                "checkpoint_sec",
                type=_DURATION,
                default=0.0,
                help="Checkpoint after this delay, then restore in a new driver (e.g. 5s).",
            ),
            _opt(
                "--emission/--no-emission",
                default=False,
                help="Build the emission feature and keep captured artifacts.",
            ),
            _opt(
                "--env",
                "env_vars",
                type=_ENV_PAIR,
                multiple=True,
                help="Guest NAME=VALUE; repeatable.",
            ),
            _arg("argv", nargs=-1, required=True, type=click.UNPROCESSED),
        ],
    )
    _register(
        "queue",
        "Run the Go context queue against the Rust queue peer.",
        run_queue,
        [
            _opt(
                "--reuse",
                type=click.Choice(("released", "state", "affine")),
                default="released",
                help="released: detached across slots; state: slot 0; affine: affine handover.",
            ),
            _opt(
                "--rounds",
                type=_POS_INT,
                default=16390,
                help="Producer/resume count; 16390 crosses the uint32 ticket wrap.",
            ),
            _opt(
                "--event",
                type=click.Choice(("syscall", "read", "write", "interrupt")),
                default="syscall",
                help="syscall, read, write, or interrupt.",
            ),
        ],
    )
    _register("syscall", "Run the Go syscall thread against the Rust syscall peer.", run_syscall)
    _register(
        "execution",
        "Run the /dev/xta64 execution entry through a static A64 guest.",
        run_execution,
    )
    _register("floating", "Run the xta64 x87/MMX conversion probe.", run_floating)
    _register(
        "wine-probe",
        "Run the /dev/xta64 Wine ARM64EC/WoW64 fast-path probe through a static A64 guest.",
        run_wine_probe,
    )
    _register(
        "wine",
        "Run the native ARM64 Wine 11 container E2E suite (smoke, Mono, Gecko, Vulkan/DXVK/VKD3D).",
        run_wine,
        [
            _opt(
                "--image",
                default=WINE_IMAGE_DEFAULT,
                help=f"Wine reference container image on device (default {WINE_IMAGE_DEFAULT}).",
            ),
            _opt(
                "--dxvk",
                type=click.Choice(("auto", "3", "2", "1", "off")),
                default="auto",
                help="DXVK profile: auto (by Vulkan version/features), 3 (3.2.1), 2 (2.7.1), 1 (1.10.3), or off.",
            ),
            _opt(
                "--vkd3d",
                type=click.Choice(("auto", "on", "off")),
                default="auto",
                help="VKD3D-Proton 3.2 toggle: auto (Vulkan >= 1.3), on, or off.",
            ),
            _opt(
                "--skip-graphics",
                is_flag=True,
                default=False,
                help="Skip Vulkan/DXVK/VKD3D checks and omit dev.asl.graphics.",
            ),
            _opt(
                "--vulkan-driver",
                default="",
                help=(
                    "Optional host absolute path to custom Vulkan driver .so "
                    "(e.g. Mesa Turnip) passed via dev.asl.graphics.vulkan-driver."
                ),
            ),
            _opt(
                "--timeout",
                "timeout_sec",
                type=_DURATION,
                default="5m",
                help="Container execution deadline (e.g. 5m, 600s).",
            ),
        ],
        require_serial=True,
    )
    _register(
        "inference",
        "Run KServe v2 / Triton inference E2E tests (raw, /dev/shm, isolation, lifecycle).",
        run_inference,
        [
            _opt(
                "--stress-rounds",
                type=_NONNEG_INT,
                default=20,
                help="Repeated load/shm/infer/unload rounds for FD & PSS stability checks.",
            ),
            _opt(
                "--infers-per-round",
                type=_POS_INT,
                default=3,
                help="Inference calls executed per load/unload stress round.",
            ),
            _opt(
                "--isolation-rounds",
                type=_POS_INT,
                default=10,
                help="Concurrent inference rounds per container in dual-container isolation test.",
            ),
            _opt(
                "--expect-missing-split",
                is_flag=True,
                default=False,
                help="Assert dev.asl.inference fails when split_inference is not installed.",
            ),
        ],
        require_serial=True,
    )


def _register_x64_and_ops_commands() -> None:
    _register(
        "x64-inputs",
        "Build the xta64 loader and raw x86/x64 guest programs into a rootfs.",
        run_x64_inputs,
        [
            _opt("--output", default="tests/build/xta64", help="Directory that receives rootfs/."),
            _opt(
                "--official",
                is_flag=True,
                default=False,
                help="Include official Box64 manifest programs and runtime libraries.",
            ),
            _opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture to stage: 64, 32, or all.",
            ),
            _opt(
                "--manifest",
                default="",
                help="Custom Box64 manifest JSON; also copies its test programs and runtime libs.",
            ),
        ],
    )
    _register(
        "box64",
        "Run the official Box64 (64-bit / 32-bit) tests through the installed APK and runsc.",
        run_box64,
        [
            _opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture: 64, 32, or all.",
            ),
            _opt(
                "--list",
                "list_only",
                is_flag=True,
                default=False,
                help="Only write manifest.json; no device.",
            ),
        ],
    )
    _register(
        "box64-suite",
        "Run official Box64 manifest tests through hosted runs.",
        run_box64_suite,
        [
            _opt("--rootfs", required=True, help="Rootfs from x64-inputs --official."),
            _opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture: 64, 32, or all.",
            ),
            _opt(
                "--manifest",
                default="",
                help="Optional Box64 manifest JSON (default official manifest for --arch).",
            ),
            _opt(
                "--timeout", "timeout_sec", type=_DURATION, default="2m", help="Per-test deadline."
            ),
        ],
    )
    _register(
        "go",
        "Run core Go package tests on the device.",
        run_go_tests,
        [
            _opt("--run", "run_filter", default="", help="go test -run expression."),
            _opt(
                "--root",
                "as_root",
                is_flag=True,
                default=False,
                help="Run as root through `su 0` (userdebug devices).",
            ),
        ],
    )
    _register(
        "runsc",
        "Run host devtools/runsc integration tests against the installed APK.",
        run_runsc_tests,
        [
            _opt("--rootfs", required=True, help="Existing Android rootfs with /bin/busybox."),
            _opt(
                "--run",
                "run_filter",
                default="^TestAndroid",
                help="go test -run expression for black-box tests in tests/devtools.",
            ),
        ],
        require_serial=True,
    )

    def _validate_features(
        _ctx: click.Context,
        param: click.Parameter,
        value: str,
    ) -> str:
        if not value:
            return ""
        try:
            parse_install_features(value)
        except ValueError as exc:
            raise click.BadParameter(str(exc), param=param) from exc
        return value

    def _run_install_cli(
        ctx: DeviceContext,
        *,
        release: bool,
        with_test: bool,
        splits: bool,
        features: str,
    ) -> None:
        if features.strip() and not splits:
            raise click.UsageError("--features requires --splits")
        run_install(ctx, release=release, with_test=with_test, splits=splits, features=features)

    _register(
        "install",
        "Build and install debug/release APK (or split APKs) and optional test APK.",
        _run_install_cli,
        [
            _opt(
                "--release",
                is_flag=True,
                default=False,
                help="Build and install release artifacts instead of debug artifacts.",
            ),
            _opt(
                "--test",
                "with_test",
                is_flag=True,
                default=False,
                help="Also build and install //app:rosetta_android_test.",
            ),
            _opt(
                "--splits",
                is_flag=True,
                default=False,
                help="Build and install base + feature split APKs via `adb install-multiple`.",
            ),
            _opt(
                "--features",
                default="",
                callback=_validate_features,
                help=(
                    "Comma-separated feature split names with --splits "
                    f"({','.join(SPLIT_FEATURES)}, all, or none/empty for base only)."
                ),
            ),
        ],
        create_report_dir=False,
    )
    _register(
        "baseline-profile",
        "Collect ART Baseline & Startup Profiles into app/profiles/ on a connected device.",
        run_baseline_profile,
    )
    _register(
        "instrument",
        "Run a JUnit class or method from the installed Android test APK.",
        run_instrument,
        [_arg("target_class")],
        require_serial=True,
    )


def _register_upstream_commands() -> None:
    _register(
        "upstream",
        "Run fixed-release gVisor syscall tests through APK and runsc.",
        run_upstream_with_bins,
        [
            _opt(
                "--arch",
                type=click.Choice(("arm64", "x86_64")),
                default="arm64",
                help="Guest architecture: arm64 or x86_64.",
            ),
            _opt("--jobs", type=click.IntRange(1, 2), default=2, help="Concurrent shards: 1 or 2."),
            _opt("--filter", "gtest_filter", default="", help="GTest filter for diagnostic runs."),
            _opt(
                "--supplemental-timeout",
                type=_NONNEG_INT,
                default=0,
                help="Seconds for binaries without an upstream syscall_test declaration.",
            ),
            _opt(
                "--probe",
                is_flag=True,
                default=False,
                help="Run standalone guest programs instead of GTest binaries.",
            ),
            _opt(
                "--bin",
                "bin_dir",
                default="",
                help="Directory of custom guest programs (default: Bazel //tests/upstream targets).",
            ),
            _opt(
                "--probe-timeout",
                type=_POS_INT,
                default=300,
                help="Seconds per standalone probe.",
            ),
            _opt(
                "--env",
                "env_vars",
                type=_ENV_PAIR,
                multiple=True,
                help="NAME=VALUE for guest; repeatable.",
            ),
            _arg("targets", nargs=-1),
        ],
        require_serial=True,
    )
    _register(
        "upstream-compare",
        "Check a baseline against a reference run and historical pass sets; no device.",
        run_upstream_compare,
        [
            _opt("--reference-run", required=True, help="summary.json of the previous baseline."),
            _opt(
                "--pass-sets",
                "pass_sets_path",
                default="tests/upstream/reference/pass-sets.json",
                help="Historical target pass sets JSON.",
            ),
            _arg("summary_path"),
        ],
        common=False,
        bazel_config_only=True,
        create_report_dir=False,
    )
    _register(
        "ntsync",
        "Run Linux ntsync selftests and contract tests through the APK.",
        run_ntsync,
        require_serial=True,
    )


def _register_bench_commands() -> None:
    _register(
        "cpubench",
        "Run public CPU benchmarks on native A64, native Box64, and shim Hosted peers.",
        run_cpubench,
        [
            _opt("--driver", default="", help="hosted-probe executable for shim sides."),
            _opt("--peer", "peers", multiple=True, help="LABEL=PATH of a hosted_peer; repeatable."),
            _opt(
                "--side",
                "sides",
                multiple=True,
                help="native, box64, a64:LABEL, or x64:LABEL; repeatable.",
            ),
            _opt(
                "--bench",
                "benchmarks",
                type=click.Choice(tuple(CPUBENCH_RUNS)),
                multiple=True,
                help="coremark, scimark2, 7zz, or speedtest1; repeatable.",
            ),
            _opt("--rounds", type=_POS_INT, default=3, help="Number of rounds."),
        ],
    )
    _register(
        "graphics",
        "Run the graphics regression gate natively and in a display container.",
        run_graphics,
        [
            _opt("--apk", default="", help="Install this APK before running (preserves data)."),
            _opt(
                "--rounds",
                type=_POS_INT,
                default=1,
                help="Rounds; odd rounds run guest first.",
            ),
            _opt(
                "--frames",
                type=_POS_INT,
                default=60,
                help="Frames for core/desktop-gl benchmarks.",
            ),
            _opt(
                "--kms-frames",
                type=_POS_INT,
                default=200,
                help="Frames for kms_scanout_* cases.",
            ),
            _opt(
                "--contexts",
                type=_POS_INT,
                default=GRAPHICS_DEFAULT_CTX,
                help="Concurrent independent contexts for context_capacity.",
            ),
            _opt("--image", default="", help="Reuse this existing container image."),
            _opt("--container", default="", help="Reuse this running display container ID."),
            _opt(
                "--desktop",
                type=click.Choice(("phosh", "plasma")),
                default=None,
                help="Optional desktop audit: phosh or plasma.",
            ),
        ],
    )
    _register(
        "graphics-compare",
        "Compare baseline and candidate graphics JSONL against regression gates; no device.",
        run_graphics_compare,
        [_arg("baseline"), _arg("candidate")],
        common=False,
        create_report_dir=False,
    )
    _register(
        "gpubench",
        "Run GPU benchmarks (GFXBench 4.0, GFXBench 5.0, vkmark) natively and in container.",
        run_gpubench,
        [
            _opt(
                "--suite",
                type=click.Choice(("all", "gfxbench4", "gfxbench5", "vkmark")),
                default="all",
                help="Suite: all, gfxbench4, gfxbench5, or vkmark.",
            ),
            _opt(
                "--scenes",
                type=CsvChoice(GFXBENCH4_DEFAULT_SCENES, label="GFXBench 4.0 scene"),
                default=",".join(GFXBENCH4_DEFAULT_SCENES),
                help="Comma-separated GFXBench 4.0 test IDs.",
            ),
            _opt(
                "--scenes5",
                type=CsvChoice(GFXBENCH5_DEFAULT_SCENES, label="GFXBench 5.0 scene"),
                default=",".join(GFXBENCH5_DEFAULT_SCENES),
                help="Comma-separated GFXBench 5.0 test IDs.",
            ),
            _opt(
                "--play-time",
                "play_time_ms",
                type=_NONNEG_INT,
                default=0,
                help="GFXBench 4.0/5.0 play_time override in ms (0 = official 60-64.3s).",
            ),
            _opt(
                "--texture-type",
                type=click.Choice(("Auto", "ETC2", "ASTC")),
                default="Auto",
                help="GFXBench texture_type: Auto (ETC2 for 4.0, ASTC for 5.0), ETC2, or ASTC.",
            ),
            _opt("--size", default="800x600", help="vkmark offscreen render resolution WxH."),
            _opt(
                "--duration",
                type=_POS_INT,
                default=5,
                help="vkmark per-scene duration in seconds (10 = upstream default).",
            ),
            _opt(
                "--rounds",
                type=_POS_INT,
                default=1,
                help="Alternating rounds (odd runs guest first).",
            ),
        ],
    )
    _register(
        "netbench",
        "Run network benchmarks (iperf3, netperf) across native, lo, sandbox, and bridge.",
        run_netbench,
        [
            _opt(
                "--paths",
                type=CsvChoice(NETBENCH_ALL_PATHS, label="netbench path", allow_all=True),
                default="all",
                help=f"Comma-separated paths: all or subset of {','.join(NETBENCH_ALL_PATHS)}.",
            ),
            _opt(
                "--duration",
                type=_POS_INT,
                default=5,
                help="Per-test duration in seconds.",
            ),
            _opt(
                "--crr-duration",
                type=_POS_INT,
                default=3,
                help="TCP_CRR duration in seconds.",
            ),
            _opt(
                "--rounds",
                type=_POS_INT,
                default=1,
                help="Number of rounds (median reported).",
            ),
            _opt(
                "--cpu-profile/--no-cpu-profile",
                default=True,
                help="Capture per-process user/sys CPU% during TCP TX.",
            ),
        ],
    )


_register_runtime_commands()
_register_x64_and_ops_commands()
_register_upstream_commands()
_register_bench_commands()
