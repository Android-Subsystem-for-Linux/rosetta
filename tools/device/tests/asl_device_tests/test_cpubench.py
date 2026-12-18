"""Tests for CPU benchmark ELF detection, command construction, and score parsing."""

from __future__ import annotations

import struct
from pathlib import Path

import pytest

from asl_device.bench.cpu import CPUBenchRunner, cpubench_score, is_static_elf
from asl_device.core.context import DeviceContext
from asl_device.core.workspace import DeviceWorkspace
from devtools_common.adb_sync import AdbClient


def _write_minimal_elf(tmp_path: Path, *, with_interp: bool) -> Path:
    ehdr_size = 64
    phdr_size = 56
    buf = bytearray(ehdr_size + phdr_size)
    buf[0:4] = b"\x7fELF"
    buf[4] = 2  # ELFCLASS64
    buf[5] = 1  # ELFDATA2LSB
    buf[6] = 1  # EV_CURRENT
    struct.pack_into("<HHI", buf, 16, 2, 183, 1)  # ET_EXEC, EM_AARCH64, EV_CURRENT
    struct.pack_into("<Q", buf, 32, ehdr_size)  # e_phoff
    struct.pack_into("<HHH", buf, 52, ehdr_size, phdr_size, 1)  # ehsize, phentsize, phnum
    prog_type = 3 if with_interp else 1  # PT_INTERP vs PT_LOAD
    struct.pack_into("<I", buf, ehdr_size, prog_type)
    path = tmp_path / ("dyn.elf" if with_interp else "static.elf")
    path.write_bytes(bytes(buf))
    return path


def test_is_static_elf(tmp_path: Path) -> None:
    assert is_static_elf(_write_minimal_elf(tmp_path, with_interp=False)) is True
    assert is_static_elf(_write_minimal_elf(tmp_path, with_interp=True)) is False


def test_cpubench_native_command() -> None:
    ctx = DeviceContext(root="/repo", name="cpubench", mask="c0")
    ws = DeviceWorkspace(AdbClient(), "/data/local/tmp/test", owned=False)
    runner = CPUBenchRunner(
        ctx=ctx,
        ws=ws,
        static_native={"7zz": True, "coremark": False},
    )

    static_cmd = runner.build_command("native", "7zz")
    assert "ld-linux-aarch64.so.1" not in static_cmd
    assert "./bin/7zz-aarch64" in static_cmd

    dynamic_cmd = runner.build_command("native", "coremark")
    assert "ref/lib/ld-linux-aarch64.so.1" in dynamic_cmd
    assert "bin/coremark-aarch64" in dynamic_cmd


def test_cpubench_score_parsers() -> None:
    cm = (
        "seedcrc          : 0xe9f5\n"
        "[0]crclist       : 0xe714\n"
        "Iterations/Sec   : 18423.5\n"
        "Correct operation validated.\n"
    )
    score, check = cpubench_score("coremark", cm)
    assert score == 18423.5
    assert "0xe9f5" in check and "0xe714" in check

    st = "    TOTAL....................................................   12.345s\nVerification Hash: deadbeef\n"
    assert cpubench_score("speedtest1", st) == (12.345, "deadbeef")

    with pytest.raises(ValueError, match="not validated"):
        cpubench_score("coremark", "Iterations/Sec : 100.0\n")
