"""Unit tests for devtools_common shared runtime, ADB, subprocess, and H2 CONNECT helpers."""

from __future__ import annotations

import asyncio
import hashlib
from pathlib import Path
from unittest import mock

import pytest

from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.adb_core import (
    AdbError,
    AppTarget,
    build_adb_args,
    parse_port_line,
    resolve_adb_bin,
)
from devtools_common.adb_sync import AdbClient
from devtools_common.docker_tunnel import DockerTlsBundle, LoopbackDockerBridge
from devtools_common.duration import (
    format_go_duration,
    parse_go_duration_nanos,
    parse_go_duration_seconds,
)
from devtools_common.net import parse_port
from devtools_common.platform import (
    CancelError,
    CancelToken,
    ape_argv,
    is_windows,
    run_poll,
)
from devtools_common.subprocess_util import ExecResult, exec_file, run_process_logged


@pytest.mark.parametrize(
    ("raw", "allow_zero", "expected"),
    [
        ("1", False, 1),
        ("65535", False, 65535),
        ("0", False, None),
        ("0", True, 0),
        ("65536", False, None),
        ("-1", False, None),
        ("abc", False, None),
        ("80 ", False, None),
    ],
)
def test_parse_port(raw: str, allow_zero: bool, expected: int | None) -> None:
    assert parse_port(raw, allow_zero=allow_zero) == expected


_TEST_TARGET = AppTarget("com.example.test")


def test_app_target_defaults() -> None:
    target = AppTarget("com.example.app")
    assert target.devtools_authority == "com.example.app.devtools"
    assert target.supervisor_component == "com.example.app/com.github.asl.process.SupervisorService"
    assert target.main_activity_component == "com.example.app/com.example.app.MainShellActivity"
    assert target.docker_tunnel_remote == "localabstract:com.example.app.docker"
    with pytest.raises(ValueError, match="non-empty"):
        AppTarget("")


def test_parse_port_line_valid_and_invalid() -> None:
    assert parse_port_line("  43210\r\n", "forward") == 43210
    with pytest.raises(AdbError):
        parse_port_line("not-a-port", "forward")


def test_resolve_adb_bin_env_and_local_properties(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    exe = "adb.exe" if is_windows() else "adb"
    sdk_env = tmp_path / "sdk-env"
    (sdk_env / "platform-tools").mkdir(parents=True)
    adb_env = sdk_env / "platform-tools" / exe
    adb_env.write_text("", encoding="utf-8")

    monkeypatch.setenv("ANDROID_HOME", str(sdk_env))
    monkeypatch.delenv("ANDROID_SDK_ROOT", raising=False)
    assert resolve_adb_bin(str(tmp_path)) == str(adb_env)

    sdk_prop = tmp_path / "sdk-prop"
    (sdk_prop / "platform-tools").mkdir(parents=True)
    adb_prop = sdk_prop / "platform-tools" / exe
    adb_prop.write_text("", encoding="utf-8")
    (tmp_path / "local.properties").write_text(f"# comment\nsdk.dir={sdk_prop}\n", encoding="utf-8")

    monkeypatch.delenv("ANDROID_HOME", raising=False)
    assert resolve_adb_bin(str(tmp_path)) == str(adb_prop)
    assert resolve_adb_bin(str(tmp_path / "missing")) == "adb"


def test_build_adb_args_and_ape_argv() -> None:
    assert build_adb_args("", ["devices"]) == ["devices"]
    assert build_adb_args("SER123", ["shell", "id"]) == ["-s", "SER123", "shell", "id"]
    argv = ape_argv("/path/to/devtools", "--help")
    if is_windows():
        assert argv == ["/path/to/devtools", "--help"]
    else:
        assert argv == ["/bin/sh", "/path/to/devtools", "--help"]


def test_adb_client_helpers(tmp_path: Path) -> None:
    client = AdbClient(serial="DEV1", adb_bin="/usr/bin/adb")
    assert client.argv("devices") == ["/usr/bin/adb", "-s", "DEV1", "devices"]
    assert client.devtools_argv("/bin/devtools", "display", "close")[-4:] == [
        "--device",
        "DEV1",
        "display",
        "close",
    ]
    assert client.runsc_argv("/bin/devtools", "list")[-3:] == ["DEV1", "runsc", "list"]

    no_serial = AdbClient(serial="", adb_bin="/usr/bin/adb")
    assert "--device" not in no_serial.devtools_argv("/bin/devtools", "display", "close")
    assert no_serial.devtools_argv("/bin/devtools", "display", "close")[-2:] == ["display", "close"]

    with mock.patch.object(client, "shell", return_value="") as shell_mock:
        client.start_main_activity(_TEST_TARGET.main_activity_component)
        shell_mock.assert_called_once_with(
            "am", "start", "-W", "-n", _TEST_TARGET.main_activity_component
        )

    with mock.patch.object(client, "shell", return_value="package:/data/app/base.apk"):
        assert client.apk_path("com.example.app") == "/data/app/base.apk"

    with mock.patch.object(client, "shell", return_value=""), pytest.raises(AdbError):
        client.apk_path("com.example.app")

    with mock.patch.object(
        client,
        "shell",
        side_effect=["package:/data/app/base.apk", "deadbeef  /data/app/base.apk"],
    ):
        assert client.installed_sha256("com.example.app") == "deadbeef"

    multi_pm_path = (
        "package:/data/app/pkg/split_graphics.apk\n"
        "package:/data/app/pkg/base.apk\n"
        "package:/data/app/pkg/split_audio.apk\n"
    )
    with mock.patch.object(client, "shell", return_value=multi_pm_path):
        assert client.apk_paths("com.example.app") == [
            "/data/app/pkg/split_graphics.apk",
            "/data/app/pkg/base.apk",
            "/data/app/pkg/split_audio.apk",
        ]
        assert client.apk_path("com.example.app") == "/data/app/pkg/base.apk"

    with (
        mock.patch.object(client, "shell", return_value="not-a-package-line"),
        pytest.raises(AdbError),
    ):
        client.apk_paths("com.example.app")

    sha_out_a = (
        "1111  /data/app/pkg/base.apk\n"
        "2222  /data/app/pkg/split_audio.apk\n"
        "3333  /data/app/pkg/split_graphics.apk\n"
    )
    sha_out_b = (
        "3333  /data/app/pkg/split_graphics.apk\n"
        "1111  /data/app/pkg/base.apk\n"
        "2222  /data/app/pkg/split_audio.apk\n"
    )
    expected_multi_sha = hashlib.sha256(
        b"base.apk=1111\nsplit_audio.apk=2222\nsplit_graphics.apk=3333\n"
    ).hexdigest()
    with mock.patch.object(client, "shell", side_effect=[multi_pm_path, sha_out_a]) as shell_mock:
        assert client.installed_sha256("com.example.app") == expected_multi_sha
        assert shell_mock.call_args_list[1].args == (
            "sha256sum",
            "/data/app/pkg/base.apk",
            "/data/app/pkg/split_audio.apk",
            "/data/app/pkg/split_graphics.apk",
        )
    with mock.patch.object(client, "shell", side_effect=[multi_pm_path, sha_out_b]):
        assert client.installed_sha256("com.example.app") == expected_multi_sha

    with mock.patch.object(client, "output", return_value="Success") as out_mock:
        client.install_multiple([Path("/tmp/base.apk"), "/tmp/split_graphics.apk"])
        out_mock.assert_called_once_with(
            "install-multiple",
            "-r",
            "-t",
            "/tmp/base.apk",
            "/tmp/split_graphics.apk",
        )

    with mock.patch.object(client, "output", return_value="Success") as out_mock:
        client.install_multiple(["/tmp/base.apk"], allow_test=False, replace=False)
        out_mock.assert_called_once_with("install-multiple", "/tmp/base.apk")

    with pytest.raises(ValueError, match="at least one APK"):
        client.install_multiple([])

    with mock.patch.object(client, "shell", side_effect=["10234", "10234"]):
        assert client.owner("run-as", "com.example.app") == (10234, 10234)

    with (
        mock.patch.object(client, "shell", return_value="mWakefulness=Asleep"),
        pytest.raises(AdbError),
    ):
        client.check_screen_awake()

    if not is_windows():
        log_path = tmp_path / "cmd.log"
        direct_log = tmp_path / "direct.log"
        assert run_process_logged(["/bin/sh", "-c", "printf 'hello\\n'"], direct_log) == 0
        assert direct_log.read_text(encoding="utf-8") == "hello\n"
        with mock.patch.object(
            client, "argv", return_value=["/bin/sh", "-c", "printf 'logged\\n'"]
        ):
            rc = client.run_logged(["ignored"], log_path)
            assert rc == 0
            assert log_path.read_text(encoding="utf-8") == "logged\n"


def test_go_duration_parse_and_format() -> None:
    assert parse_go_duration_nanos("1m30s") == 90_000_000_000
    assert parse_go_duration_nanos("10µs") == 10_000
    assert parse_go_duration_nanos("10μs") == 10_000
    assert parse_go_duration_nanos(".5s") == 500_000_000
    assert parse_go_duration_nanos("-2ms") == -2_000_000
    assert parse_go_duration_nanos("0") == 0
    with pytest.raises(ValueError, match="invalid duration"):
        parse_go_duration_nanos("30")

    assert parse_go_duration_seconds("60s") == 60.0
    assert parse_go_duration_seconds("1m30s") == 90.0
    assert parse_go_duration_seconds("500ms") == 0.5
    assert parse_go_duration_seconds("30", allow_bare_seconds=True) == 30.0
    assert parse_go_duration_seconds("", allow_bare_seconds=True) == 0.0
    with pytest.raises(ValueError, match="invalid duration"):
        parse_go_duration_seconds("30")
    with pytest.raises(ValueError, match="invalid duration"):
        parse_go_duration_seconds("nan", allow_bare_seconds=True)

    assert format_go_duration(0.0) == "0s"
    assert format_go_duration(60.0) == "60s"
    assert format_go_duration(0.5) == "500ms"
    assert format_go_duration(0.0001) == "100us"
    assert format_go_duration(0.00000005) == "50ns"


def test_cancel_token_link_and_race() -> None:
    async def _scenario() -> None:
        parent = CancelToken()
        child, unlink = CancelToken.link(parent)
        try:
            parent.cancel("stop-now")
            assert child.cancelled
            assert child.reason == "stop-now"
            with pytest.raises(CancelError):
                await CancelToken.race(asyncio.sleep(10), child)
        finally:
            unlink()

    run_poll(_scenario())


def test_async_adb_device_resolve_and_forward() -> None:
    async def _scenario() -> None:
        dev = AsyncAdbDevice("", adb_bin="/fake/adb")

        async def _fake_exec(
            file: str,
            args: list[str],
            **_kwargs: object,
        ) -> ExecResult:
            assert file == "/fake/adb"
            if args == ["get-serialno"]:
                return ExecResult(0, b"EMU5554\n", b"", False, False, "")
            if args == ["-s", "EMU5554", "forward", "tcp:0", "localabstract:test"]:
                return ExecResult(0, b"51234\n", b"", False, False, "")
            raise AssertionError(f"unexpected args: {args}")

        with mock.patch("devtools_common.adb_async.exec_file", side_effect=_fake_exec):
            port = await dev.forward("localabstract:test")
        assert dev.serial == "EMU5554"
        assert port == 51234

    run_poll(_scenario())


def test_exec_file_basic() -> None:
    if is_windows():
        return

    async def _scenario() -> None:
        res = await exec_file("/bin/sh", ["-c", "printf 'ok'"], timeout_ms=5000)
        assert res.exit_code == 0
        assert res.stdout == b"ok"
        assert res.format_error("sh") is None

    run_poll(_scenario())


def test_loopback_docker_bridge_cleans_up_thread_and_forward_on_failure() -> None:
    removed_ports: list[int] = []

    async def _fake_resolve(self: AsyncAdbDevice, _cancel: CancelToken) -> str:
        self.serial = "DEV1"
        return "DEV1"

    async def _fake_start_supervisor(self: AsyncAdbDevice, _cancel: CancelToken) -> None:
        return None

    async def _fake_forward(self: AsyncAdbDevice, _remote: str, _cancel: CancelToken) -> int:
        return 45678

    async def _fake_remove_forward(self: AsyncAdbDevice, port: int) -> None:
        removed_ports.append(port)

    async def _fake_bundle(*_args: object, **_kwargs: object) -> DockerTlsBundle:
        return DockerTlsBundle(cert_pem="CERT", key_pem="KEY")

    # 1. Server bind failure must still remove the created adb forward and stop the thread.
    bridge = LoopbackDockerBridge("DEV1", adb_bin="/fake/adb", target=_TEST_TARGET)
    with (
        mock.patch.object(AsyncAdbDevice, "resolve", _fake_resolve),
        mock.patch.object(AsyncAdbDevice, "start_supervisor", _fake_start_supervisor),
        mock.patch.object(AsyncAdbDevice, "forward", _fake_forward),
        mock.patch.object(AsyncAdbDevice, "remove_forward", _fake_remove_forward),
        mock.patch("devtools_common.docker_tunnel.wait_for_tls_bundle", _fake_bundle),
        mock.patch("asyncio.start_server", side_effect=OSError("bind failed")),
        pytest.raises(RuntimeError, match="bind failed"),
    ):
        bridge.start(timeout=5.0)
    assert not bridge._thread.is_alive()
    assert removed_ports == [45678]

    # 2. Startup timeout must cancel and join the background thread cleanly.
    async def _slow_resolve(self: AsyncAdbDevice, cancel: CancelToken) -> str:
        await CancelToken.race(asyncio.sleep(10.0), cancel)
        return "DEV1"

    slow_bridge = LoopbackDockerBridge("DEV1", adb_bin="/fake/adb", target=_TEST_TARGET)
    with (
        mock.patch.object(AsyncAdbDevice, "resolve", _slow_resolve),
        pytest.raises(RuntimeError, match="timed out"),
    ):
        slow_bridge.start(timeout=0.05)
    assert not slow_bridge._thread.is_alive()
