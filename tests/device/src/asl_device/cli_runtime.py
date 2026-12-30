"""Click subcommand registration for runtime test commands."""

from __future__ import annotations

import click

from .cli_common import DURATION, ENV_PAIR, NONNEG_INT, POS_INT, arg, opt, register_command
from .runtime.audio import run_audio_oboe
from .runtime.hosted import run_hosted
from .runtime.inference import run_inference
from .runtime.interop import run_execution, run_floating, run_queue, run_syscall, run_wine_probe
from .runtime.shim import (
    TSO_LITMUS_DEFAULT_FILTER,
    TSO_LITMUS_DEFAULT_ROUNDS,
    run_shim,
    run_tso_litmus,
)
from .runtime.wine import WINE_IMAGE_DEFAULT, run_wine


def register_runtime_commands(group: click.Group) -> None:
    register_command(
        group,
        "audio-oboe",
        "Run the Android Oboe output tests on a device.",
        run_audio_oboe,
        [
            opt("--binary", default="", help="Use an already built Android audio test binary."),
            arg("extra_args", nargs=-1, type=click.UNPROCESSED),
        ],
        require_serial=True,
    )
    register_command(
        group,
        "shim",
        "Run shim library unit tests on the device.",
        run_shim,
        [
            opt("--release", is_flag=True, default=False, help="Build tests with release profile."),
            opt("--binary", default="", help="Run an already built test executable."),
            opt(
                "--emission/--no-emission",
                default=True,
                help="Capture SHIM_EMIT_DIR artifacts and decode them with NDK LLVM.",
            ),
            opt(
                "--env",
                "env_vars",
                type=ENV_PAIR,
                multiple=True,
                help="NAME=VALUE for test process; repeatable.",
            ),
            arg("extra_args", nargs=-1, type=click.UNPROCESSED),
        ],
    )
    register_command(
        group,
        "tso-litmus",
        "Run multi-core x64 TSO litmus tests (x64_ordering.rs) on device.",
        run_tso_litmus,
        [
            opt(
                "--rounds",
                type=POS_INT,
                default=TSO_LITMUS_DEFAULT_ROUNDS,
                help=(
                    "Iterations per litmus scenario via SHIM_ORDERING_ROUNDS "
                    f"(default {TSO_LITMUS_DEFAULT_ROUNDS})."
                ),
            ),
            opt(
                "--release/--debug",
                default=True,
                help="Build shim_unit_test with android_release (default) or android_debug.",
            ),
            opt("--binary", default="", help="Run an already built shim_unit_test binary."),
            opt(
                "--filter",
                "test_filter",
                default=TSO_LITMUS_DEFAULT_FILTER,
                help=f"Rust test filter prefix (default {TSO_LITMUS_DEFAULT_FILTER}).",
            ),
            opt(
                "--env",
                "env_vars",
                type=ENV_PAIR,
                multiple=True,
                help="Extra NAME=VALUE for test process; repeatable.",
            ),
        ],
    )
    register_command(
        group,
        "hosted",
        "Run a guest rootfs program through Go Sentry and the shim executor.",
        run_hosted,
        [
            opt(
                "--rootfs",
                required=True,
                help="Ordinary guest rootfs directory prepared by caller.",
            ),
            opt(
                "--remote-dir",
                default="",
                help="Reuse and keep this /data/local/tmp directory, including Sentry data.",
            ),
            opt(
                "--timeout",
                "timeout_sec",
                type=DURATION,
                default=0.0,
                help="Child cancellation and guest wait deadline (e.g. 60s, 2m).",
            ),
            opt(
                "--checkpoint",
                "checkpoint_sec",
                type=DURATION,
                default=0.0,
                help="Checkpoint after this delay, then restore in a new driver (e.g. 5s).",
            ),
            opt(
                "--emission/--no-emission",
                default=False,
                help="Build the emission feature and keep captured artifacts.",
            ),
            opt(
                "--env",
                "env_vars",
                type=ENV_PAIR,
                multiple=True,
                help="Guest NAME=VALUE; repeatable.",
            ),
            arg("argv", nargs=-1, required=True, type=click.UNPROCESSED),
        ],
    )
    register_command(
        group,
        "queue",
        "Run the Go context queue against the Rust queue peer.",
        run_queue,
        [
            opt(
                "--reuse",
                type=click.Choice(("released", "state", "affine")),
                default="released",
                help="released: detached across slots; state: slot 0; affine: affine handover.",
            ),
            opt(
                "--rounds",
                type=POS_INT,
                default=16390,
                help="Producer/resume count; 16390 crosses the uint32 ticket wrap.",
            ),
            opt(
                "--event",
                type=click.Choice(("syscall", "read", "write", "interrupt")),
                default="syscall",
                help="syscall, read, write, or interrupt.",
            ),
        ],
    )
    register_command(
        group,
        "syscall",
        "Run the Go syscall thread against the Rust syscall peer.",
        run_syscall,
    )
    register_command(
        group,
        "execution",
        "Run the /dev/xta64 execution entry through a static A64 guest.",
        run_execution,
    )
    register_command(
        group,
        "floating",
        "Run the xta64 x87/MMX conversion probe.",
        run_floating,
    )
    register_command(
        group,
        "wine-probe",
        "Run the /dev/xta64 Wine ARM64EC/WoW64 fast-path probe through a static A64 guest.",
        run_wine_probe,
    )
    register_command(
        group,
        "wine",
        "Run the native ARM64 Wine 11 container E2E suite (smoke, Mono, Gecko, Vulkan/DXVK/VKD3D, ntdll winetest).",
        run_wine,
        [
            opt(
                "--image",
                default=WINE_IMAGE_DEFAULT,
                help=f"Wine reference container image on device (default {WINE_IMAGE_DEFAULT}).",
            ),
            opt(
                "--dxvk",
                type=click.Choice(("auto", "3", "2", "1", "off")),
                default="auto",
                help="DXVK profile: auto (by Vulkan version/features), 3 (3.2.1), 2 (2.7.1), 1 (1.10.3), or off.",
            ),
            opt(
                "--vkd3d",
                type=click.Choice(("auto", "on", "off")),
                default="auto",
                help="VKD3D-Proton 3.2 toggle: auto (Vulkan >= 1.3), on, or off.",
            ),
            opt(
                "--skip-graphics",
                is_flag=True,
                default=False,
                help="Skip Vulkan/DXVK/VKD3D checks and set dev.asl.graphics=false.",
            ),
            opt(
                "--vulkan-driver",
                default="",
                help=(
                    "Optional Vulkan driver spec passed via dev.asl.graphics.vulkan-driver: "
                    "'system', 'builtin:<id>', 'custom:<hex16>', or absolute host .so path."
                ),
            ),
            opt(
                "--timeout",
                "timeout_sec",
                type=DURATION,
                default="10m",
                help="Container execution deadline (e.g. 10m, 600s).",
            ),
        ],
        require_serial=True,
    )
    register_command(
        group,
        "inference",
        "Run KServe v2 / Triton inference E2E tests (raw, /dev/shm, isolation, lifecycle).",
        run_inference,
        [
            opt(
                "--stress-rounds",
                type=NONNEG_INT,
                default=20,
                help="Repeated load/shm/infer/unload rounds for FD & PSS stability checks.",
            ),
            opt(
                "--infers-per-round",
                type=POS_INT,
                default=3,
                help="Inference calls executed per load/unload stress round.",
            ),
            opt(
                "--isolation-rounds",
                type=POS_INT,
                default=10,
                help="Concurrent inference rounds per container in dual-container isolation test.",
            ),
            opt(
                "--expect-missing-split",
                is_flag=True,
                default=False,
                help="Assert dev.asl.inference fails when split_inference is not installed.",
            ),
        ],
        require_serial=True,
    )
