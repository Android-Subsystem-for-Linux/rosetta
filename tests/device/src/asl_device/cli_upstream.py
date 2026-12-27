"""Click subcommand registration for upstream syscall baseline commands."""

from __future__ import annotations

import click

from .cli_common import ENV_PAIR, NONNEG_INT, POS_INT, arg, opt, register_command
from .upstream.compare import run_upstream_compare
from .upstream.ntsync import run_ntsync
from .upstream.runner import run_upstream_with_bins


def register_upstream_commands(group: click.Group) -> None:
    register_command(
        group,
        "upstream",
        "Run fixed-release gVisor syscall tests through APK and runsc.",
        run_upstream_with_bins,
        [
            opt(
                "--arch",
                type=click.Choice(("arm64", "x86_64")),
                default="arm64",
                help="Guest architecture: arm64 or x86_64.",
            ),
            opt("--jobs", type=click.IntRange(1, 2), default=2, help="Concurrent shards: 1 or 2."),
            opt("--filter", "gtest_filter", default="", help="GTest filter for diagnostic runs."),
            opt(
                "--supplemental-timeout",
                type=NONNEG_INT,
                default=0,
                help="Seconds for binaries without an upstream syscall_test declaration.",
            ),
            opt(
                "--probe",
                is_flag=True,
                default=False,
                help="Run standalone guest programs instead of GTest binaries.",
            ),
            opt(
                "--bin",
                "bin_dir",
                default="",
                help="Directory of custom guest programs (default: Bazel //tests/upstream targets).",
            ),
            opt(
                "--probe-timeout",
                type=POS_INT,
                default=300,
                help="Seconds per standalone probe.",
            ),
            opt(
                "--env",
                "env_vars",
                type=ENV_PAIR,
                multiple=True,
                help="NAME=VALUE for guest; repeatable.",
            ),
            arg("targets", nargs=-1),
        ],
        require_serial=True,
    )
    register_command(
        group,
        "upstream-compare",
        "Check a baseline against a reference run and historical pass sets; no device.",
        run_upstream_compare,
        [
            opt("--reference-run", required=True, help="summary.json of the previous baseline."),
            opt(
                "--pass-sets",
                "pass_sets_path",
                default="tests/upstream/reference/pass-sets.json",
                help="Historical target pass sets JSON.",
            ),
            arg("summary_path"),
        ],
        common=False,
        bazel_config_only=True,
        create_report_dir=False,
    )
    register_command(
        group,
        "ntsync",
        "Run Linux ntsync selftests and contract tests through the APK.",
        run_ntsync,
        require_serial=True,
    )
