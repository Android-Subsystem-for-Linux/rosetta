"""Tests for the Click CLI command registry, duration parsing, and passthrough options."""

from __future__ import annotations

import pytest
from click.testing import CliRunner

from asl_device.cli import cli
from asl_device.core.context import format_go_duration, parse_duration_seconds

_EXPECTED_COMMANDS = {
    "audio-oboe",
    "baseline-profile",
    "box64",
    "box64-suite",
    "cpubench",
    "execution",
    "floating",
    "go",
    "gpubench",
    "graphics",
    "graphics-compare",
    "hosted",
    "install",
    "instrument",
    "netbench",
    "ntsync",
    "queue",
    "runsc",
    "shim",
    "syscall",
    "upstream",
    "upstream-compare",
    "x64-inputs",
}


def test_all_23_subcommands_registered_and_help_works() -> None:
    assert set(cli.commands.keys()) == _EXPECTED_COMMANDS
    runner = CliRunner()
    root_res = runner.invoke(cli, ["--help"])
    assert root_res.exit_code == 0
    for name in sorted(_EXPECTED_COMMANDS):
        res = runner.invoke(cli, [name, "--help"])
        assert res.exit_code == 0, f"{name} --help failed: {res.output}"


def test_duration_parsing_and_formatting() -> None:
    assert parse_duration_seconds("60s") == 60.0
    assert parse_duration_seconds("2m") == 120.0
    assert parse_duration_seconds("1m30s") == 90.0
    assert parse_duration_seconds("500ms") == 0.5
    assert parse_duration_seconds("0") == 0.0
    assert format_go_duration(60.0) == "60s"
    assert format_go_duration(0.5) == "500ms"
    with pytest.raises(ValueError, match="invalid duration"):
        parse_duration_seconds("bogus")
