"""Regression tests for box64 staging cleanup."""

from __future__ import annotations

from pathlib import Path
from unittest import mock

import pytest

from asl_device.core.context import DeviceContext
from asl_device.x64.box64 import Box64Test, _staged_box64


def test_staged_box64_cleans_up_private_dir_on_exception(tmp_path: Path) -> None:
    run_as_calls: list[tuple[str, ...]] = []

    class _FakeAdb:
        def run_as(self, _pkg: str, *args: str) -> str:
            run_as_calls.append(args)
            if args == ("pwd",):
                return "/data/user/0/com.github.asl.rosetta"
            return ""

        def owner(self, *_args: str) -> tuple[int, int]:
            return (10001, 10001)

        def output(self, *_args: str) -> str:
            return ""

        def start_main_activity(self, component: str) -> None:
            assert component.endswith("/com.github.asl.rosetta.MainShellActivity")

    ctx = mock.MagicMock(spec=DeviceContext)
    ctx.report = str(tmp_path)
    ctx.new_adb.return_value = _FakeAdb()

    ref_file = tmp_path / "ref.txt"
    ref_file.write_bytes(b"ok")
    tests = [Box64Test(name="t01", program="test01", args=(), reference="ref01.txt", env=())]

    with (
        mock.patch(
            "asl_device.x64.box64.collect_box64_files", return_value={"test01": str(ref_file)}
        ),
        pytest.raises(RuntimeError, match="test boom"),
        _staged_box64(ctx, tests, {"ref01.txt": str(ref_file)}) as (_root, run_id),
    ):
        assert run_id.startswith("box64-")
        raise RuntimeError("test boom")

    assert any(
        args[:2] == ("rm", "-rf") and args[2].startswith("files/box64-") for args in run_as_calls
    )
