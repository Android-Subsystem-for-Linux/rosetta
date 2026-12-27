"""Click CLI exposing device operations, runtime tests, x64 suites, and benchmarks."""

from __future__ import annotations

import click

from .cli_bench import register_bench_commands
from .cli_runtime import register_runtime_commands
from .cli_upstream import register_upstream_commands
from .cli_x64_ops import register_x64_and_ops_commands


@click.group(
    context_settings={"help_option_names": ["-h", "--help"]},
    help=(
        "Build device test inputs via Bazel and run them on an Android device over adb.\n\n"
        "Invoke via `bazel run //tests/device -- COMMAND [OPTIONS]`."
    ),
)
def cli() -> None:
    pass


register_runtime_commands(cli)
register_x64_and_ops_commands(cli)
register_upstream_commands(cli)
register_bench_commands(cli)
