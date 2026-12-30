"""Click subcommand registration for x64 and device operations commands."""

from __future__ import annotations

import click

from .cli_common import DURATION, ENV_PAIR, arg, opt, register_command
from .core.context import DeviceContext
from .ops.install import (
    SPLIT_FEATURES,
    parse_install_features,
    run_baseline_profile,
    run_install,
)
from .ops.instrument import run_instrument
from .runtime.gotest import run_go_tests, run_runsc_tests
from .x64.box64 import run_box64, run_box64_suite
from .x64.inputs import run_x64_inputs
from .x64.nodejs import NODEJS_X64_DEFAULT_IMAGES, run_nodejs_x64


def register_x64_and_ops_commands(group: click.Group) -> None:
    register_command(
        group,
        "x64-inputs",
        "Build the xta64 loader and raw x86/x64 guest programs into a rootfs.",
        run_x64_inputs,
        [
            opt("--output", default="tests/build/xta64", help="Directory that receives rootfs/."),
            opt(
                "--official",
                is_flag=True,
                default=False,
                help="Include official Box64 manifest programs and runtime libraries.",
            ),
            opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture to stage: 64, 32, or all.",
            ),
            opt(
                "--manifest",
                default="",
                help="Custom Box64 manifest JSON; also copies its test programs and runtime libs.",
            ),
        ],
    )
    register_command(
        group,
        "box64",
        "Run the official Box64 (64-bit / 32-bit) tests through the installed APK and runsc.",
        run_box64,
        [
            opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture: 64, 32, or all.",
            ),
            opt(
                "--list",
                "list_only",
                is_flag=True,
                default=False,
                help="Only write manifest.json; no device.",
            ),
        ],
    )
    register_command(
        group,
        "box64-suite",
        "Run official Box64 manifest tests through hosted runs.",
        run_box64_suite,
        [
            opt("--rootfs", required=True, help="Rootfs from x64-inputs --official."),
            opt(
                "--arch",
                type=click.Choice(("64", "32", "all")),
                default="64",
                help="Box64 official suite architecture: 64, 32, or all.",
            ),
            opt(
                "--manifest",
                default="",
                help="Optional Box64 manifest JSON (default official manifest for --arch).",
            ),
            opt("--timeout", "timeout_sec", type=DURATION, default="2m", help="Per-test deadline."),
        ],
    )
    register_command(
        group,
        "nodejs-x64",
        "Run official dynamic Node.js x64 (linux/amd64) E2E checks (version, compute, Wasm, worker_threads, crypto, https).",
        run_nodejs_x64,
        [
            opt(
                "--image",
                "images",
                multiple=True,
                help=(
                    "linux/amd64 Node.js image(s) to verify; repeatable "
                    f"(default {', '.join(NODEJS_X64_DEFAULT_IMAGES)})."
                ),
            ),
            opt(
                "--pull",
                is_flag=True,
                default=False,
                help="Pull missing or non-amd64 image(s) for linux/amd64 via the device Docker daemon.",
            ),
            opt(
                "--https-url",
                default="",
                help="Optional live https:// URL to verify in addition to self-contained loopback TLS.",
            ),
            opt(
                "--env",
                "env_vars",
                type=ENV_PAIR,
                multiple=True,
                help="Extra container NAME=VALUE (e.g. BOX64_DYNAREC_STRONGMEM=2); repeatable.",
            ),
            opt(
                "--timeout",
                "timeout_sec",
                type=DURATION,
                default="5m",
                help="Per-image container deadline (e.g. 5m, 300s).",
            ),
        ],
        require_serial=True,
    )
    register_command(
        group,
        "go",
        "Run core Go package tests on the device.",
        run_go_tests,
        [
            opt("--run", "run_filter", default="", help="go test -run expression."),
            opt(
                "--root",
                "as_root",
                is_flag=True,
                default=False,
                help="Run as root through `su 0` (userdebug devices).",
            ),
        ],
    )
    register_command(
        group,
        "runsc",
        "Run host devtools/runsc integration tests against the installed APK.",
        run_runsc_tests,
        [
            opt("--rootfs", required=True, help="Existing Android rootfs with /bin/busybox."),
            opt(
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

    register_command(
        group,
        "install",
        "Build and install debug/release APK (or split APKs) and optional test APK.",
        _run_install_cli,
        [
            opt(
                "--release",
                is_flag=True,
                default=False,
                help="Build and install release artifacts instead of debug artifacts.",
            ),
            opt(
                "--test",
                "with_test",
                is_flag=True,
                default=False,
                help="Also build and install //app:rosetta_android_test.",
            ),
            opt(
                "--splits",
                is_flag=True,
                default=False,
                help="Build and install base + feature split APKs via `adb install-multiple`.",
            ),
            opt(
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
    register_command(
        group,
        "baseline-profile",
        "Collect ART Baseline & Startup Profiles into app/profiles/ on a connected device.",
        run_baseline_profile,
    )
    register_command(
        group,
        "instrument",
        "Run a JUnit class or method from the installed Android test APK.",
        run_instrument,
        [arg("target_class")],
        require_serial=True,
    )
