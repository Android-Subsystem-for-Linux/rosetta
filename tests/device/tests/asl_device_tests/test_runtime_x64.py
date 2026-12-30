"""Regression tests for box64 staging/signal-ymm, nodejs-x64, and tso-litmus runners."""

from __future__ import annotations

import json
import tarfile
from collections.abc import Mapping, Sequence
from io import BytesIO
from pathlib import Path
from types import TracebackType
from typing import Any
from unittest import mock

import pytest

from asl_device.core.context import DeviceContext, ExitCodeError
from asl_device.core.docker import DockerClient
from asl_device.core.native_runner import NativeRunSpec
from asl_device.runtime.shim import parse_tso_litmus_log, run_tso_litmus
from asl_device.x64.box64 import (
    SIGNAL_YMM_PROGRAM,
    SIGNAL_YMM_TARGET,
    SIGNAL_YMM_TEST,
    Box64Test,
    _serialize_box64_test,
    _staged_box64,
    load_box64_suite,
    read_box64_manifest,
    run_box64_tests,
)
from asl_device.x64.nodejs import (
    NODEJS_X64_PLATFORM,
    parse_nodejs_selftest_json,
    run_nodejs_x64,
)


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


def _make_box64_fake_outputs(tmp_path: Path) -> tuple[dict[str, list[str]], Path]:
    m64 = tmp_path / "m64.json"
    m64.write_text(
        json.dumps(
            {
                "tests": [
                    {
                        "name": "bootSyscall",
                        "program": "tests/test01",
                        "args": [],
                        "reference": "tests/ref01.txt",
                        "env": [],
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    m32 = tmp_path / "m32.json"
    m32.write_text(
        json.dumps(
            {
                "tests": [
                    {
                        "name": "bootSyscall_32bits",
                        "program": "tests32/test01",
                        "args": [],
                        "reference": "tests32/ref01.txt",
                        "env": [],
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    signal_bin = tmp_path / "signal-ymm"
    signal_bin.write_bytes(b"\x7fELF")
    ref01 = tmp_path / "tests" / "ref01.txt"
    ref01.parent.mkdir(parents=True)
    ref01.write_bytes(b"hello\n")
    ref32 = tmp_path / "tests32" / "ref01.txt"
    ref32.parent.mkdir(parents=True)
    ref32.write_bytes(b"hello32\n")
    fake_outputs = {
        "@box64_src//:official_tests_manifest": [str(m64)],
        "@box64_src//:official_tests_data": [str(ref01)],
        "@box64_src//:official_tests32_manifest": [str(m32)],
        "@box64_src//:official_tests32_data": [str(ref32)],
        SIGNAL_YMM_TARGET: [str(signal_bin)],
    }
    return fake_outputs, signal_bin


def test_box64_suite_includes_signal_ymm_under_default_avx_and_validates_exit_40(
    tmp_path: Path,
) -> None:
    fake_outputs, signal_bin = _make_box64_fake_outputs(tmp_path)
    ctx = mock.MagicMock(spec=DeviceContext)
    ctx.report = str(tmp_path / "report")
    Path(ctx.report).mkdir()

    with mock.patch("asl_device.x64.box64.bazel_build_outputs", return_value=(fake_outputs, "")):
        _, tests_all, data_all = load_box64_suite(ctx, arch="all")
        _, tests_32, _ = load_box64_suite(ctx, arch="32")

    assert [t.name for t in tests_all] == [
        "bootSyscall",
        "bootSyscall_32bits",
        "xta64_signal_ymm",
    ]
    assert data_all[SIGNAL_YMM_PROGRAM] == str(signal_bin)
    assert SIGNAL_YMM_TEST.env == ()
    assert [t.name for t in tests_32] == ["bootSyscall_32bits"]

    rt_path = tmp_path / "roundtrip.json"
    rt_path.write_text(
        json.dumps({"tests": [_serialize_box64_test(SIGNAL_YMM_TEST)]}), encoding="utf-8"
    )
    assert read_box64_manifest(str(rt_path)) == [SIGNAL_YMM_TEST]

    seen_envs: list[list[str]] = []

    def _exec_pass(test: Box64Test, env: list[str]) -> tuple[int, bool, bytes]:
        seen_envs.append(env)
        if test.name == "xta64_signal_ymm":
            return (40, False, b"xta64 signal ymm: ok\n")
        return (0, False, b"hello\n")

    run_box64_tests(ctx, "Box64", [tests_all[0], SIGNAL_YMM_TEST], data_all, _exec_pass)
    assert all(not any(e.startswith("BOX64_AVX=") for e in env) for env in seen_envs)
    summary = json.loads(Path(ctx.report, "summary.json").read_text(encoding="utf-8"))
    assert summary["passed"] == 2 and summary["total"] == 2

    with pytest.raises(ExitCodeError):
        run_box64_tests(
            ctx,
            "Box64",
            [SIGNAL_YMM_TEST],
            data_all,
            lambda _t, _e: (0, False, b"xta64 signal ymm: ok\n"),
        )


def _node_summary_line(
    *,
    arch: str = "x64",
    failed_checks: list[str] | None = None,
    include_external: bool = False,
) -> str:
    checks: dict[str, Any] = {
        "version_and_arch": {"status": "pass", "version": "v20.19.0", "arch": arch},
        "compute": {"status": "pass", "primes": 5133, "dot": 24567.625},
        "wasm": {"status": "pass", "sum_squares": "333833500", "mem_sum": 98176},
        "worker_threads": {"status": "pass", "workers": 4, "total_atomics": 80000},
        "crypto": {"status": "pass", "aes_gcm_bytes": 65536},
        "https_loopback": {"status": "pass", "protocol": "TLSv1.3"},
    }
    if include_external:
        checks["https_external"] = {"status": "pass", "status_code": 200, "bytes": 128}
    return json.dumps(
        {
            "node_version": "v20.19.0",
            "arch": arch,
            "platform": "linux",
            "v8_version": "11.3.244.8",
            "openssl_version": "3.0.15",
            "checks": checks,
            "failed_checks": [] if failed_checks is None else failed_checks,
        }
    )


def test_parse_nodejs_selftest_json_validates_required_checks() -> None:
    parsed = parse_nodejs_selftest_json("banner\n" + _node_summary_line() + "\n")
    assert parsed["arch"] == "x64"
    with pytest.raises(ValueError, match="missing checks: https_external"):
        parse_nodejs_selftest_json(_node_summary_line(), expect_external_https=True)
    parsed_ext = parse_nodejs_selftest_json(
        _node_summary_line(include_external=True), expect_external_https=True
    )
    assert parsed_ext["checks"]["https_external"]["status"] == "pass"


class _FakeNodeAdb:
    adb_bin = "/sdk/adb"

    def ensure_screen_awake(self) -> None:
        return None

    def start_main_activity(self, _comp: str) -> None:
        return None


class _FakeNodeDocker:
    def __init__(self, initial_arch: str | None, stdout: str) -> None:
        self.arch = initial_arch
        self.stdout = stdout
        self.pulled: list[tuple[str, str]] = []
        self.created_platform = ""
        self.created_env: list[str] = []
        self.archived_names: list[str] = []
        self.removed: list[str] = []

    def __enter__(self) -> _FakeNodeDocker:
        return self

    def __exit__(
        self,
        _t: type[BaseException] | None,
        _e: BaseException | None,
        _tb: TracebackType | None,
    ) -> None:
        return None

    def inspect_image(self, _ref: str) -> dict[str, Any] | None:
        if self.arch is None:
            return None
        return {"Id": "sha256:node", "Architecture": self.arch}

    def pull_image(self, ref: str, *, platform: str = "", timeout: float = 600.0) -> None:
        assert timeout > 0
        self.pulled.append((ref, platform))
        self.arch = "amd64"

    def create_container(
        self,
        _image: str,
        _cmd: Sequence[str],
        labels: Mapping[str, str] | None = None,
        env: Sequence[str] | None = None,
        *,
        platform: str = "",
    ) -> str:
        assert labels is None
        self.created_platform = platform
        self.created_env = list(env or [])
        return "cid-node"

    def put_archive(self, _cid: str, dst_dir: str, tar_bytes: bytes) -> None:
        assert dst_dir == "/tmp"
        with tarfile.open(fileobj=BytesIO(tar_bytes), mode="r:") as tf:
            self.archived_names = tf.getnames()

    def start_container(self, _cid: str) -> None:
        return None

    def wait_container(self, _cid: str, *, timeout: float = 180.0) -> int:
        assert timeout > 0
        return 0

    def container_logs(self, _cid: str, *, timeout: float = 30.0) -> tuple[str, str]:
        assert timeout > 0
        return (self.stdout + "\n", "")

    def remove_container(self, cid: str) -> None:
        self.removed.append(cid)


def test_run_nodejs_x64_enforces_amd64_pull_and_runs_selftest(tmp_path: Path) -> None:
    ctx = mock.MagicMock(spec=DeviceContext)
    ctx.serial = "DEV1"
    ctx.report = str(tmp_path)
    ctx.new_adb.return_value = _FakeNodeAdb()

    wrong_arch = _FakeNodeDocker("arm64", _node_summary_line())
    with (
        mock.patch.object(DockerClient, "connect", return_value=wrong_arch),
        pytest.raises(RuntimeError, match="Architecture='arm64'"),
    ):
        run_nodejs_x64(
            ctx,
            images=("node:20-slim",),
            pull=False,
            https_url="",
            env_vars=(),
            timeout_sec=120.0,
        )

    pull_docker = _FakeNodeDocker("arm64", _node_summary_line())
    with mock.patch.object(DockerClient, "connect", return_value=pull_docker):
        run_nodejs_x64(
            ctx,
            images=("node:20-slim",),
            pull=True,
            https_url="",
            env_vars=("BOX64_DYNAREC_STRONGMEM=2",),
            timeout_sec=120.0,
        )
    assert pull_docker.pulled == [("node:20-slim", NODEJS_X64_PLATFORM)]
    assert pull_docker.created_platform == NODEJS_X64_PLATFORM
    assert pull_docker.created_env == ["BOX64_DYNAREC_STRONGMEM=2"]
    assert pull_docker.archived_names == ["asl_node_x64_selftest.mjs"]
    assert pull_docker.removed == ["cid-node"]
    written = json.loads(Path(ctx.report, "summary.json").read_text(encoding="utf-8"))
    assert written["all_passed"] is True
    assert written["results"][0]["arch"] == "x64"

    spoofed = _FakeNodeDocker("amd64", _node_summary_line(arch="arm64"))
    with (
        mock.patch.object(DockerClient, "connect", return_value=spoofed),
        pytest.raises(RuntimeError, match="nodejs-x64 verification failed"),
    ):
        run_nodejs_x64(
            ctx,
            images=("node:20-slim",),
            pull=False,
            https_url="",
            env_vars=(),
            timeout_sec=120.0,
        )


def test_tso_litmus_runner_and_log_parser(tmp_path: Path) -> None:
    sample_log = (
        "running 2 tests\n"
        "x64 SFENCE/LFENCE MP: 20000 rounds, forbidden=0\n"
        "x64 ScalarTso MP: 20000 rounds, forbidden=0\n"
        "test result: ok. 2 passed; 0 failed\n"
    )
    parsed = parse_tso_litmus_log(sample_log, expected_rounds=20000)
    assert parsed == [
        {"scenario": "SFENCE/LFENCE MP", "rounds": 20000, "forbidden": 0},
        {"scenario": "ScalarTso MP", "rounds": 20000, "forbidden": 0},
    ]
    with pytest.raises(RuntimeError, match="expected 50000"):
        parse_tso_litmus_log(sample_log, expected_rounds=50000)
    with pytest.raises(RuntimeError, match="produced no"):
        parse_tso_litmus_log("test result: ok. 0 passed\n")

    ctx = mock.MagicMock(spec=DeviceContext)
    ctx.report = str(tmp_path)
    ctx.mask = "08"
    ctx.path.side_effect = lambda p: p

    # Single-core mask must be rejected before running.
    with pytest.raises(ValueError, match="at least 2 CPU cores"):
        run_tso_litmus(
            ctx,
            rounds=20000,
            release=True,
            binary="/tmp/shim_unit_test",
            test_filter="runtime::tests::x64_ordering::",
            env_vars=(),
        )

    # Multi-core mask runs with SHIM_ORDERING_ROUNDS, emission=False, and writes summary.json.
    ctx.mask = "0f"
    captured: list[NativeRunSpec] = []

    def _fake_push(_ctx: DeviceContext, spec: NativeRunSpec) -> None:
        captured.append(spec)
        Path(tmp_path, "device.log").write_text(sample_log, encoding="utf-8")

    with mock.patch("asl_device.runtime.shim.push_and_run_native", side_effect=_fake_push):
        run_tso_litmus(
            ctx,
            rounds=20000,
            release=True,
            binary="/tmp/shim_unit_test",
            test_filter="runtime::tests::x64_ordering::",
            env_vars=("EXTRA=1",),
        )

    assert len(captured) == 1
    spec = captured[0]
    assert spec.emission is False
    assert spec.lib_config == "android_release"
    assert spec.env == ["SHIM_ORDERING_ROUNDS=20000", "EXTRA=1"]
    summary = json.loads(Path(tmp_path, "summary.json").read_text(encoding="utf-8"))
    assert summary["all_zero_forbidden"] is True
    assert summary["total_scenarios"] == 2

    # Duplicate SHIM_ORDERING_ROUNDS via --env must fail fast.
    with pytest.raises(ValueError, match="pass --rounds"):
        run_tso_litmus(
            ctx,
            rounds=20000,
            release=True,
            binary="/tmp/shim_unit_test",
            test_filter="runtime::tests::x64_ordering::",
            env_vars=("SHIM_ORDERING_ROUNDS=5",),
        )
