"""Unit tests for the Wine 11 device test runner."""

from __future__ import annotations

import json
from collections.abc import Mapping, Sequence
from pathlib import Path
from types import TracebackType
from typing import Any

import pytest

from asl_device.core.context import DeviceContext, LauncherContext
from asl_device.core.docker import DockerClient
from asl_device.core.workspace import DeviceWorkspace
from asl_device.runtime import wine


def _winetest_entry(
    module: str,
    status: str,
    *,
    exit_code: int = 0,
    summary_found: bool = True,
    executed: int = 0,
    todo: int = 0,
    failures: int = 0,
    known_failures_count: int = 0,
    blocked_max_unknown_failures: int | None = None,
    blocked_reason: str | None = None,
    skipped: int = 0,
    known_skips: list[str] | None = None,
) -> dict[str, Any]:
    return {
        "module": module,
        "status": status,
        "exit_code": exit_code,
        "timed_out": False,
        "summary_found": summary_found,
        "executed": executed,
        "todo": todo,
        "flaky": 0,
        "failures": failures,
        "known_failures_count": known_failures_count,
        "unknown_failures_count": 0,
        "over_budget_rules": [],
        "blocked_max_unknown_failures": blocked_max_unknown_failures,
        "blocked_reason": blocked_reason,
        "skipped": skipped,
        "known_skips": [] if known_skips is None else known_skips,
        "other_skips": [],
        "failure_lines": [],
    }


def _sample_summary(*, dxvk_profile: str = "3", failed_checks: list[str] | None = None) -> str:
    payload: dict[str, Any] = {
        "wine_version": "wine-11.16",
        "vulkan_version": "1.3",
        "dxvk_profile": dxvk_profile,
        "vkd3d_enabled": True,
        "ntsync_device": True,
        "wineserver_ntsync_fd": True,
        "emulator_x64_verified": True,
        "emulator_x86_verified": True,
        "smoke_x64": True,
        "smoke_x86": True,
        "mono_x64": {"status": "pass", "clr": "v4", "seh_ok": True, "gc_ok": True, "sync_ok": True},
        "mono_x86": {"status": "pass", "clr": "v4", "seh_ok": True, "gc_ok": True, "sync_ok": True},
        "probes_x64": [],
        "probes_x86": [],
        "winetest_x64": [
            _winetest_entry(
                "exception",
                "pass_known_failures",
                exit_code=2,
                executed=1000,
                todo=2,
                failures=2,
                known_failures_count=2,
                skipped=1,
                known_skips=["AVX is not supported."],
            ),
            _winetest_entry(
                "virtual",
                "known_blocked_upstream",
                exit_code=5,
                summary_found=False,
                blocked_max_unknown_failures=0,
                blocked_reason="readonly 3rdparty/gvisor omits ESR_MAGIC",
            ),
        ],
        "winetest_x86": [
            _winetest_entry(
                "exception",
                "pass",
                executed=800,
                todo=1,
                skipped=1,
                known_skips=["Exception 0 broken on Wow64"],
            ),
        ],
        "failed_checks": [] if failed_checks is None else failed_checks,
    }
    return "selftest noise\n" + json.dumps(payload) + "\n"


class _FakeAdb:
    def __init__(self) -> None:
        self.adb_bin = "/sdk/platform-tools/adb"
        self.calls: list[str] = []

    def ensure_screen_awake(self) -> None:
        self.calls.append("awake")

    def start_main_activity(self, component: str) -> None:
        assert component.endswith("/com.github.asl.rosetta.MainShellActivity")
        self.calls.append("start_main")


class _FakeDocker:
    def __init__(
        self,
        *,
        exists: bool = True,
        exit_code: int = 0,
        stdout: str = "",
        stderr: str = "",
    ) -> None:
        self.exists = exists
        self.exit_code = exit_code
        self.stdout = stdout or _sample_summary()
        self.stderr = stderr
        self.created_labels: dict[str, str] = {}
        self.created_env: list[str] = []
        self.created_image = ""
        self.created_cmd: list[str] = []
        self.put_dst = ""
        self.put_tar = b""
        self.removed_cid = ""

    def __enter__(self) -> _FakeDocker:
        return self

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        _exc: BaseException | None,
        _tb: TracebackType | None,
    ) -> None:
        return None

    def image_exists(self, _ref: str) -> bool:
        return self.exists

    def create_container(
        self,
        image: str,
        cmd: Sequence[str],
        labels: Mapping[str, str] | None = None,
        env: Sequence[str] | None = None,
    ) -> str:
        self.created_image = image
        self.created_cmd = list(cmd)
        self.created_labels = dict(labels) if labels else {}
        self.created_env = list(env) if env else []
        return "cid-wine"

    def put_archive(self, _cid: str, dst_dir: str, tar_bytes: bytes) -> None:
        self.put_dst = dst_dir
        self.put_tar = tar_bytes

    def start_container(self, _cid: str) -> None:
        return None

    def wait_container(self, _cid: str, *, timeout: float = 180.0) -> int:
        assert timeout > 0
        return self.exit_code

    def container_logs(self, _cid: str, *, timeout: float = 30.0) -> tuple[str, str]:
        assert timeout > 0
        return self.stdout, self.stderr

    def remove_container(self, cid: str) -> None:
        self.removed_cid = cid


def _make_ctx(tmp_path: Path) -> DeviceContext:
    report_dir = tmp_path / "report"
    report_dir.mkdir()
    return DeviceContext(
        root=str(tmp_path),
        name="wine",
        serial="DEV1",
        report=str(report_dir),
        launcher=LauncherContext(config={}, data_paths={}, runfiles_dir=""),
    )


def _stage_exes(tmp_path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for name in (
        "asl-wine-selftest",
        "smoke_x64.exe",
        "smoke_x86.exe",
        "wine_stack_probe_x64.exe",
        "wine_stack_probe_x86.exe",
        "ntdll_test_x64.exe",
        "ntdll_test_x86.exe",
        "winetest_known.json",
    ):
        p = tmp_path / name
        if name.endswith(".exe"):
            p.write_bytes(b"MZ")
        elif name == "asl-wine-selftest":
            p.write_bytes(b"#!/bin/sh\n")
        else:
            p.write_bytes(b"{}")
        out[name] = str(p)
    return out


def test_run_wine_rejects_invalid_vulkan_driver_options(tmp_path: Path) -> None:
    ctx = _make_ctx(tmp_path)
    with pytest.raises(ValueError, match="cannot be combined"):
        wine.run_wine(
            ctx,
            image=wine.WINE_IMAGE_DEFAULT,
            dxvk="auto",
            vkd3d="auto",
            skip_graphics=True,
            vulkan_driver="/data/drivers/vulkan.so",
            timeout_sec=60.0,
        )
    for bad in ("relative/vulkan.so", "builtin:Bad", "custom:1234", "/dir/", "/a/../b.so"):
        with pytest.raises(ValueError, match="builtin:<id>"):
            wine.run_wine(
                ctx,
                image=wine.WINE_IMAGE_DEFAULT,
                dxvk="auto",
                vkd3d="auto",
                skip_graphics=False,
                vulkan_driver=bad,
                timeout_sec=60.0,
            )


@pytest.mark.parametrize(
    "driver_spec",
    (
        "builtin:turnip",
        "builtin:panvk",
        "builtin:panvk-bifrost",
        "builtin:radv-xclipse",
        "system",
        "custom:0123456789abcdef",
    ),
)
def test_run_wine_accepts_vulkan_driver_specs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    driver_spec: str,
) -> None:
    ctx = _make_ctx(tmp_path)
    exes = _stage_exes(tmp_path)
    fake_adb = _FakeAdb()
    fake_docker = _FakeDocker(stdout=_sample_summary(dxvk_profile="1"))
    monkeypatch.setattr(wine, "_build_guest_exes", lambda _ctx: exes)
    monkeypatch.setattr(DeviceContext, "new_adb", lambda _self: fake_adb)
    monkeypatch.setattr(DockerClient, "connect", lambda *_a, **_kw: fake_docker)

    wine.run_wine(
        ctx,
        image=wine.WINE_IMAGE_DEFAULT,
        dxvk="auto",
        vkd3d="auto",
        skip_graphics=False,
        vulkan_driver=driver_spec,
        timeout_sec=60.0,
    )

    assert fake_docker.created_labels["dev.asl.graphics.vulkan-driver"] == driver_spec
    summary = json.loads(Path(ctx.report, "summary.json").read_text(encoding="utf-8"))
    assert summary["vulkan_driver"] == driver_spec


def test_run_wine_dxvk3_and_vulkan_driver_uses_adb_without_workspace(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ctx = _make_ctx(tmp_path)
    exes = _stage_exes(tmp_path)
    fake_adb = _FakeAdb()
    fake_docker = _FakeDocker(stdout=_sample_summary(dxvk_profile="3"))
    driver_path = "/data/user/0/com.github.asl.rosetta/files/drivers/vulkan.turnip.so"
    connect_calls: list[tuple[str, str]] = []

    def _forbid_workspace(_ctx: DeviceContext) -> DeviceWorkspace:
        raise AssertionError("run_wine must not open DeviceWorkspace")

    def _fake_connect(serial: str, *, adb_bin: str = "adb") -> _FakeDocker:
        connect_calls.append((serial, adb_bin))
        return fake_docker

    monkeypatch.setattr(DeviceWorkspace, "open", _forbid_workspace)
    monkeypatch.setattr(wine, "_build_guest_exes", lambda _ctx: exes)
    monkeypatch.setattr(DeviceContext, "new_adb", lambda _self: fake_adb)
    monkeypatch.setattr(DockerClient, "connect", _fake_connect)

    wine.run_wine(
        ctx,
        image="rosetta-wine:custom",
        dxvk="3",
        vkd3d="on",
        skip_graphics=False,
        vulkan_driver=driver_path,
        timeout_sec=120.0,
    )

    assert connect_calls == [("DEV1", "/sdk/platform-tools/adb")]
    assert fake_adb.calls == ["awake", "start_main"]
    assert fake_docker.created_image == "rosetta-wine:custom"
    assert fake_docker.created_labels == {
        "dev.asl.audio": "true",
        "dev.asl.graphics": "true",
        "dev.asl.graphics.vulkan-driver": driver_path,
    }
    assert "ASL_WINE_DXVK=3" in fake_docker.created_env
    assert "ASL_WINE_VKD3D=on" in fake_docker.created_env
    assert "ASL_WINE_SKIP_GRAPHICS=1" not in fake_docker.created_env
    assert fake_docker.created_cmd == ["/opt/asl-wine/tests/asl-wine-selftest"]
    assert fake_docker.put_dst == "/opt/asl-wine/tests"
    assert b"asl-wine-selftest" in fake_docker.put_tar
    assert b"ntdll_test_x64.exe" in fake_docker.put_tar
    assert b"ntdll_test_x86.exe" in fake_docker.put_tar
    assert b"winetest_known.json" in fake_docker.put_tar
    assert fake_docker.removed_cid == "cid-wine"

    summary = json.loads(Path(ctx.report, "summary.json").read_text(encoding="utf-8"))
    assert summary["dxvk_profile"] == "3"
    assert summary["image"] == "rosetta-wine:custom"
    assert summary["vulkan_driver"] == driver_path
    assert summary["container_exit_code"] == 0
    assert Path(ctx.report, "stdout.log").is_file()
    assert Path(ctx.report, "stderr.log").is_file()


def test_run_wine_skip_graphics_missing_image_and_failure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ctx = _make_ctx(tmp_path)
    exes = _stage_exes(tmp_path)
    fake_adb = _FakeAdb()
    monkeypatch.setattr(wine, "_build_guest_exes", lambda _ctx: exes)
    monkeypatch.setattr(DeviceContext, "new_adb", lambda _self: fake_adb)

    skip_docker = _FakeDocker(stdout=_sample_summary(dxvk_profile="off"))
    monkeypatch.setattr(DockerClient, "connect", lambda *_a, **_kw: skip_docker)
    wine.run_wine(
        ctx,
        image=wine.WINE_IMAGE_DEFAULT,
        dxvk="off",
        vkd3d="off",
        skip_graphics=True,
        timeout_sec=60.0,
    )
    assert skip_docker.created_labels == {
        "dev.asl.audio": "true",
        "dev.asl.graphics": "false",
    }
    assert "ASL_WINE_SKIP_GRAPHICS=1" in skip_docker.created_env

    missing_docker = _FakeDocker(exists=False)
    monkeypatch.setattr(DockerClient, "connect", lambda *_a, **_kw: missing_docker)
    with pytest.raises(RuntimeError, match="is not present on the device"):
        wine.run_wine(
            ctx,
            image=wine.WINE_IMAGE_DEFAULT,
            dxvk="auto",
            vkd3d="auto",
            skip_graphics=False,
            timeout_sec=60.0,
        )

    fail_docker = _FakeDocker(
        exit_code=1, stdout=_sample_summary(dxvk_profile="3", failed_checks=["dxvk_x64"])
    )
    monkeypatch.setattr(DockerClient, "connect", lambda *_a, **_kw: fail_docker)
    with pytest.raises(RuntimeError, match="failed_checks=\\['dxvk_x64'\\]"):
        wine.run_wine(
            ctx,
            image=wine.WINE_IMAGE_DEFAULT,
            dxvk="3",
            vkd3d="auto",
            skip_graphics=False,
            timeout_sec=60.0,
        )
    assert fail_docker.removed_cid == "cid-wine"


def test_parse_wine_selftest_json_validates_winetest_statuses() -> None:
    parsed = wine.parse_wine_selftest_json(_sample_summary())
    table = wine._format_summary_table(parsed)
    assert "pass_known_failures" in table
    assert "known_failures=2" in table
    assert "known_blocked_upstream" in table
    assert "blocked_reason=readonly 3rdparty/gvisor omits ESR_MAGIC" in table

    bad = json.loads(_sample_summary().splitlines()[-1])
    bad["winetest_x64"][0]["status"] = "bogus"
    with pytest.raises(ValueError, match="invalid status 'bogus'"):
        wine.parse_wine_selftest_json(json.dumps(bad))

    blocked_with_summary = json.loads(_sample_summary().splitlines()[-1])
    blocked_with_summary["winetest_x64"][1]["summary_found"] = True
    with pytest.raises(ValueError, match="must not have summary_found=true"):
        wine.parse_wine_selftest_json(json.dumps(blocked_with_summary))

    blocked_timeout = json.loads(_sample_summary().splitlines()[-1])
    blocked_timeout["winetest_x64"][1]["timed_out"] = True
    with pytest.raises(ValueError, match="must not have timed_out=true"):
        wine.parse_wine_selftest_json(json.dumps(blocked_timeout))

    blocked_over_budget = json.loads(_sample_summary().splitlines()[-1])
    blocked_over_budget["winetest_x64"][1]["over_budget_rules"] = [
        {"pattern": "^virtual\\.c:1$", "count": 2, "max_count": 1}
    ]
    with pytest.raises(ValueError, match="must not have over_budget_rules"):
        wine.parse_wine_selftest_json(json.dumps(blocked_over_budget))

    blocked_missing_budget = json.loads(_sample_summary().splitlines()[-1])
    blocked_missing_budget["winetest_x64"][1]["blocked_max_unknown_failures"] = None
    with pytest.raises(ValueError, match="blocked_max_unknown_failures"):
        wine.parse_wine_selftest_json(json.dumps(blocked_missing_budget))

    blocked_unknown_exceeded = json.loads(_sample_summary().splitlines()[-1])
    blocked_unknown_exceeded["winetest_x64"][1]["unknown_failures_count"] = 1
    with pytest.raises(ValueError, match="exceeding budget 0"):
        wine.parse_wine_selftest_json(json.dumps(blocked_unknown_exceeded))

    pass_with_unknown = json.loads(_sample_summary().splitlines()[-1])
    pass_with_unknown["winetest_x64"][0]["unknown_failures_count"] = 1
    with pytest.raises(ValueError, match="unknown_failures_count=0"):
        wine.parse_wine_selftest_json(json.dumps(pass_with_unknown))

    pass_no_summary = json.loads(_sample_summary().splitlines()[-1])
    pass_no_summary["winetest_x86"][0]["summary_found"] = False
    with pytest.raises(ValueError, match="requires summary_found=true"):
        wine.parse_wine_selftest_json(json.dumps(pass_no_summary))
