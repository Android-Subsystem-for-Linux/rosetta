"""Tests for the Click CLI command registry, duration parsing, and passthrough options."""

from __future__ import annotations

import pytest
from click.testing import CliRunner

from asl_device.cli import cli
from asl_device.cli_types import CsvChoice
from asl_device.core.stats import parallel_map
from asl_device.runtime.wine import parse_wine_selftest_json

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
    "inference",
    "install",
    "instrument",
    "netbench",
    "nodejs-x64",
    "ntsync",
    "queue",
    "runsc",
    "shim",
    "syscall",
    "tso-litmus",
    "upstream",
    "upstream-compare",
    "wine",
    "wine-probe",
    "x64-inputs",
}


def test_all_subcommands_registered_and_help_works() -> None:
    assert set(cli.commands.keys()) == _EXPECTED_COMMANDS
    runner = CliRunner()
    root_res = runner.invoke(cli, ["--help"])
    assert root_res.exit_code == 0
    for name in sorted(_EXPECTED_COMMANDS):
        res = runner.invoke(cli, [name, "--help"])
        assert res.exit_code == 0, f"{name} --help failed: {res.output}"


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
        ["inference"],
        ["inference", "--serial", "DEV1", "--isolation-rounds", "0"],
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
        ["install", "--features", "graphics"],
        ["install", "--splits", "--features", "bogus"],
        ["install", "--splits", "--features", "graphics,,audio"],
        ["wine"],
        ["wine", "--serial", "DEV1", "--dxvk", "4"],
        ["wine", "--serial", "DEV1", "--vkd3d", "maybe"],
        ["nodejs-x64"],
        ["nodejs-x64", "--serial", "DEV1", "--env", "NO_EQUALS"],
        ["tso-litmus", "--rounds", "0"],
        ["tso-litmus", "--env", "NO_EQUALS"],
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


def test_parse_wine_selftest_json() -> None:
    sample = (
        "noise line\n"
        '{"wine_version":"wine-11.16","vulkan_version":"1.1","dxvk_profile":"1",'
        '"vkd3d_enabled":false,"ntsync_device":true,"wineserver_ntsync_fd":true,'
        '"emulator_x64_verified":true,"emulator_x86_verified":true,'
        '"smoke_x64":true,"smoke_x86":true,"mono_x64":{"status":"pass"},'
        '"mono_x86":{"status":"pass"},"probes_x64":[],"probes_x86":[],'
        '"winetest_x64":[],"winetest_x86":[],"failed_checks":[]}\n'
    )
    parsed = parse_wine_selftest_json(sample)
    assert parsed["wine_version"] == "wine-11.16"
    assert parsed["failed_checks"] == []
    parsed_v3 = parse_wine_selftest_json(sample.replace('"dxvk_profile":"1"', '"dxvk_profile":"3"'))
    assert parsed_v3["dxvk_profile"] == "3"
    with pytest.raises(ValueError, match="missing required keys"):
        parse_wine_selftest_json('{"wine_version":"wine-11.16"}\n')
    with pytest.raises(ValueError, match="no summary JSON line"):
        parse_wine_selftest_json("no json here\n")
