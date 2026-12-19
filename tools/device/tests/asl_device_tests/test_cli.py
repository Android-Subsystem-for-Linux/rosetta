"""Tests for the Click CLI command registry, duration parsing, and passthrough options."""

from __future__ import annotations

import pytest
from click.testing import CliRunner

from asl_device.cli import cli
from asl_device.cli_types import CsvChoice
from asl_device.core.stats import parallel_map
from devtools_common.duration import format_go_duration, parse_go_duration_seconds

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
    assert parse_go_duration_seconds("60s", allow_bare_seconds=True) == 60.0
    assert parse_go_duration_seconds("2m", allow_bare_seconds=True) == 120.0
    assert parse_go_duration_seconds("1m30s", allow_bare_seconds=True) == 90.0
    assert parse_go_duration_seconds("500ms", allow_bare_seconds=True) == 0.5
    assert parse_go_duration_seconds("0", allow_bare_seconds=True) == 0.0
    assert format_go_duration(60.0) == "60s"
    assert format_go_duration(0.5) == "500ms"
    with pytest.raises(ValueError, match="invalid duration"):
        parse_go_duration_seconds("bogus", allow_bare_seconds=True)


def test_cli_validation_fails_fast() -> None:
    runner = CliRunner()
    bad_invocations = (
        ["upstream"],
        ["upstream", "--serial", "", "--arch", "arm64"],
        ["upstream", "--serial", "DEV1", "--arch", "mips"],
        ["upstream", "--serial", "DEV1", "--jobs", "3"],
        ["upstream", "--serial", "DEV1", "--env", "NO_EQUALS"],
        ["ntsync"],
        ["audio-oboe"],
        ["instrument", "com.example.Test"],
        ["runsc", "--rootfs", "/tmp/r"],
        ["queue", "--reuse", "invalid"],
        ["queue", "--event", "bogus"],
        ["queue", "--rounds", "0"],
        ["shim", "--env", "=VALUE"],
        ["hosted", "--rootfs", "/tmp/r", "--timeout", "-1s", "--", "/bin/true"],
        ["cpubench", "--bench", "unknown"],
        ["graphics", "--rounds", "0"],
        ["graphics", "--desktop", "gnome"],
        ["gpubench", "--suite", "bogus"],
        ["gpubench", "--scenes", "not_a_scene"],
        ["gpubench", "--texture-type", "DXT1"],
        ["netbench", "--paths", "bogus"],
        ["netbench", "--duration", "0"],
    )
    for argv in bad_invocations:
        res = runner.invoke(cli, argv, env={"ANDROID_SERIAL": ""})
        assert res.exit_code == 2, f"argv={argv} got rc={res.exit_code}: {res.output}"


def test_csv_choice_and_parallel_map() -> None:
    choice = CsvChoice(("a", "b", "c"), label="item")
    assert choice.parse("b, a , b") == ["b", "a"]
    with pytest.raises(ValueError, match="unknown item"):
        choice.parse("z")
    with pytest.raises(ValueError, match="at least one"):
        choice.parse(" , ")

    all_choice = CsvChoice(("x", "y"), label="path", allow_all=True)
    assert all_choice.parse("all") == ["x", "y"]
    assert all_choice.parse("") == ["x", "y"]

    items = [0, 1, 2, 3, 4]
    mapped = parallel_map(items, 3, lambda n: None if n % 2 == 0 else n * 10)
    assert mapped == [None, 10, None, 30, None]
    empty: list[int] = []
    assert parallel_map(empty, 2, lambda n: n) == []
