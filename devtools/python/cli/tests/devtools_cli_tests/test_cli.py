"""Click 3-level CLI, Go flag single/double-dash, guest passthrough, and runsc subcommand tests."""

from __future__ import annotations

import json
import os
import tempfile
import unittest

import click

from devtools_cli.cli import parse_devtools_args
from devtools_cli.click_go import GoBoolFlag, GoFlagCommand, invoke_click
from devtools_cli.commands.display import DisplayCommandSpec
from devtools_cli.commands.docker import DockerCommandSpec
from devtools_cli.commands.runsc import parse_runsc_args
from devtools_cli.commands.runsc_types import ParsedCommand
from devtools_cli.io_util import UsageError
from devtools_cli.spec import NETWORK_ANNOTATION


class CliTest(unittest.TestCase):
    def test_three_level_click_dispatch_and_device_env(self) -> None:
        prev_env = os.environ.get("ANDROID_SERIAL")
        try:
            os.environ["ANDROID_SERIAL"] = "envdev"

            serial, parsed = parse_devtools_args(
                ["--device", "abc123", "docker", "--context", "dev", "--listen", "127.0.0.1:23750"]
            )
            self.assertEqual(serial, "abc123")
            assert isinstance(parsed, DockerCommandSpec)
            self.assertEqual(parsed.context_name, "dev")
            self.assertEqual(parsed.listen_host, "127.0.0.1")
            self.assertEqual(parsed.listen_port, 23750)
            self.assertTrue(parsed.context_explicit)

            # Default docker listener is 127.0.0.1:0; non-loopback or invalid ports are rejected.
            _, default_docker = parse_devtools_args(["docker"])
            assert isinstance(default_docker, DockerCommandSpec)
            self.assertEqual(default_docker.listen_host, "127.0.0.1")
            self.assertEqual(default_docker.listen_port, 0)
            self.assertEqual(default_docker.context_name, "asl")
            self.assertFalse(default_docker.context_explicit)
            for bad_docker in (
                ["docker", "--listen", "0.0.0.0:2375"],
                ["docker", "--listen", "localhost:2375"],
                ["docker", "--listen", "127.0.0.1:70000"],
                ["docker", "--socket", "/tmp/d.sock"],
            ):
                with self.assertRaises(UsageError, msg=f"argv={bad_docker}"):
                    parse_devtools_args(bad_docker)

            # Single-dash long flags work at every level (`-device`, `-quiet`, `-format=json`).
            serial_single, parsed_single = parse_devtools_args(
                ["-device", "s9", "runsc", "list", "-quiet"]
            )
            self.assertEqual(serial_single, "s9")
            assert isinstance(parsed_single, ParsedCommand)
            assert parsed_single.start is not None
            self.assertEqual(parsed_single.start.WhichOneof("command"), "list_containers")

            # Falls back to ANDROID_SERIAL when --device omitted.
            serial_env, parsed_env = parse_devtools_args(["runsc", "list", "-format=json"])
            self.assertEqual(serial_env, "envdev")
            assert isinstance(parsed_env, ParsedCommand)
            assert parsed_env.start is not None
            self.assertEqual(parsed_env.start.list_containers.format, 2)

            # Empty --device on command line is rejected.
            with self.assertRaises(UsageError):
                parse_devtools_args(["--device", "", "runsc", "list"])
            with self.assertRaises(UsageError):
                parse_devtools_args([])
            with self.assertRaises(UsageError):
                parse_devtools_args(["unknown"])
        finally:
            if prev_env is None:
                os.environ.pop("ANDROID_SERIAL", None)
            else:
                os.environ["ANDROID_SERIAL"] = prev_env

    def test_stop_at_first_positional_preserves_guest_flags(self) -> None:
        # Guest `--device`, `--help`, `-c`, `--network`, and empty args must never be swallowed.
        serial, parsed = parse_devtools_args(
            [
                "--device",
                "hostdev",
                "runsc",
                "-network=none",
                "do",
                "-root",
                "/data/rootfs",
                "/bin/sh",
                "-c",
                "echo --device guest --help",
                "",
            ]
        )
        self.assertEqual(serial, "hostdev")
        assert isinstance(parsed, ParsedCommand) and parsed.start is not None
        spec = json.loads(parsed.start.run.container.spec_json)
        self.assertEqual(
            spec["process"]["args"],
            ["/bin/sh", "-c", "echo --device guest --help", ""],
        )
        self.assertEqual(spec["annotations"][NETWORK_ANNOTATION], "none")

        # Double-dash delimiter preserves leading-dash program names.
        parsed_dd = parse_runsc_args(["do", "--root", "/data/rootfs", "--", "--weird", "-x"], "")
        assert parsed_dd.start is not None
        spec_dd = json.loads(parsed_dd.start.run.container.spec_json)
        self.assertEqual(spec_dd["process"]["args"], ["--weird", "-x"])

    def test_single_dash_go_flags_and_unsupported_upstream_flags(self) -> None:
        # Single-dash long flags must NOT be split into short flags (`-detach` != `-d -e -t ...`).
        with tempfile.TemporaryDirectory() as tmp:
            with open(os.path.join(tmp, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"ociVersion": "1.0.2"}, f)

            parsed = parse_runsc_args(
                ["-network=none", "run", "-bundle", tmp, "-detach=true", "c1"], ""
            )
            assert parsed.start is not None
            self.assertTrue(parsed.start.run.detach)
            self.assertEqual(parsed.start.run.container.container_id, "c1")

            parsed_false = parse_runsc_args(["run", "-bundle", tmp, "-detach=false", "c1"], "")
            assert parsed_false.start is not None
            self.assertFalse(parsed_false.start.run.detach)

        # Unsupported upstream runsc global flags must be rejected with UsageError (exit 2).
        for bad_args in (
            ["--platform=systrap", "list"],
            ["-platform", "systrap", "list"],
            ["--root", "/tmp/root", "list"],
            ["--debug", "list"],
            ["--network=bridge", "list"],
            ["-network=bridge", "list"],
            ["--nope", "list"],
        ):
            with self.assertRaises(UsageError):
                parse_runsc_args(bad_args, "")

        # --network=host is accepted as a valid network mode.
        host_list = parse_runsc_args(["--network=host", "list"], "")
        assert host_list.start is not None
        self.assertEqual(host_list.start.WhichOneof("command"), "list_containers")

        # --version and --help exit cleanly via local callback.
        ver = parse_runsc_args(["-version"], "")
        self.assertIsNotNone(ver.local)
        self.assertIsNone(ver.start)

        hlp = parse_runsc_args(["help", "run"], "")
        self.assertIsNotNone(hlp.local)
        self.assertIsNone(hlp.start)

        # Click --help exits with code 0 (mapped to None, not internal parse error).
        self.assertEqual(parse_devtools_args(["--help"]), ("", None))
        self.assertEqual(parse_devtools_args(["docker", "--help"]), ("", None))

    def test_run_create_restore_bundle_network(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with open(os.path.join(tmp, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"ociVersion": "1.0.2"}, f)

            run = parse_runsc_args(
                ["--network", "none", "run", "--bundle", tmp, "--detach", "c1"], ""
            )
            assert run.start is not None
            self.assertEqual(run.start.WhichOneof("command"), "run")
            self.assertEqual(run.start.run.container.container_id, "c1")
            self.assertTrue(run.start.run.detach)
            self.assertIsNone(run.retained_id)
            spec = json.loads(run.start.run.container.spec_json)
            self.assertEqual(spec["annotations"][NETWORK_ANNOTATION], "none")

            restore = parse_runsc_args(
                ["restore", "--bundle", tmp, "--image-path", "/data/ckpt", "--detach", "c2"], ""
            )
            assert restore.start is not None
            self.assertEqual(restore.start.WhichOneof("command"), "restore")
            self.assertEqual(restore.start.restore.image_path, "/data/ckpt")
            self.assertTrue(restore.start.restore.detach)
            self.assertIsNone(restore.retained_id)

            with self.assertRaises(UsageError):
                parse_runsc_args(["run", "--bundle", tmp, "bad/id"], "")

    def test_exec_and_kill_linux_signal(self) -> None:
        exec_cmd = parse_runsc_args(
            [
                "exec",
                "-cwd",
                "/work",
                "-env",
                "K=1",
                "--env=M=2",
                "c1",
                "--",
                "sh",
                "-c",
                "id --env C=3",
            ],
            "",
        )
        assert exec_cmd.start is not None
        self.assertEqual(exec_cmd.start.WhichOneof("command"), "exec")
        req = exec_cmd.start.exec.request
        self.assertEqual(req.WhichOneof("process"), "overrides")
        self.assertEqual(req.overrides.cwd, "/work")
        self.assertEqual(list(req.overrides.env), ["K=1", "M=2"])
        self.assertEqual(list(req.overrides.argv), ["sh", "-c", "id --env C=3"])

        kill_cmd = parse_runsc_args(["kill", "--all", "c1", "USR1"], "")
        assert kill_cmd.start is not None
        self.assertEqual(kill_cmd.start.WhichOneof("command"), "kill")
        self.assertEqual(kill_cmd.start.kill.signal, 10)
        self.assertTrue(kill_cmd.start.kill.all)

        kill_rt = parse_runsc_args(["kill", "c1", "64"], "")
        assert kill_rt.start is not None
        self.assertEqual(kill_rt.start.kill.signal, 64)

        with self.assertRaises(UsageError):
            parse_runsc_args(["kill", "c1", "65"], "")

    def test_go_duration_parsing(self) -> None:
        for bad in (
            ["profile", "cpu", "--duration", "30", "c1"],
            ["profile", "cpu", "--duration", "0s", "c1"],
            ["profile", "heap", "--delay", "-1s", "c1"],
            ["events", "--interval", "0", "c1"],
            ["update", "c1"],
            ["update", "--pids-limit", "0", "c1"],
            ["read", "--offset", "-1", "c1", "/etc/hosts"],
            ["ps", "--format", "xml", "c1"],
            ["list", "--format", "yaml"],
            ["debug", "--log-level", "verbose", "c1"],
            ["help", "syscalls", "--format", "xml", "c1"],
        ):
            with self.assertRaises(UsageError, msg=f"argv={bad}"):
                parse_runsc_args(bad, "")

    def test_metric_server_loopback_only(self) -> None:
        with self.assertRaises(UsageError):
            parse_runsc_args(["metric-server", "--listen", "0.0.0.0:8080"], "")

    def test_port_forward_and_misc_subcommands(self) -> None:
        pf = parse_runsc_args(["port-forward", "c1", "18080:80"], "")
        assert pf.start is not None and pf.port_forward is not None
        self.assertEqual(pf.start.port_forward.port, 80)
        self.assertEqual(pf.port_forward.local_port, 18080)

        pf_stream = parse_runsc_args(["port-forward", "--stream", "/tmp/pf.sock", "c1", "80"], "")
        assert pf_stream.port_forward is not None
        self.assertEqual(pf_stream.port_forward.unix_path, "/tmp/pf.sock")
        with self.assertRaises(UsageError):
            parse_runsc_args(["port-forward", "--stream", "/tmp/pf.sock", "c1", "8080:80"], "")

        dbg = parse_runsc_args(["debug", "--stacks", "--log-level", "debug", "c1"], "")
        assert dbg.start is not None
        self.assertTrue(dbg.start.debug.stacks)
        self.assertEqual(dbg.start.debug.log_level, 2)
        with self.assertRaises(UsageError):
            parse_runsc_args(["debug", "c1"], "")

        prof = parse_runsc_args(["profile", "cpu", "--duration", "5s", "c1"], "")
        assert prof.start is not None
        self.assertEqual(prof.start.profile.request.duration_nanos, 5_000_000_000)

        syscalls = parse_runsc_args(["help", "syscalls", "--format", "json", "c1"], "")
        assert syscalls.start is not None
        self.assertEqual(syscalls.start.syscalls.container_id, "c1")

    def test_go_bool_flag_last_write_wins_and_negation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with open(os.path.join(tmp, "config.json"), "w", encoding="utf-8") as f:
                json.dump({"ociVersion": "1.0.2"}, f)

            cases: list[tuple[list[str], bool]] = [
                (["run", "-bundle", tmp, "--detach", "--detach=false", "c1"], False),
                (["run", "-bundle", tmp, "-detach=true", "-detach=false", "c1"], False),
                (["run", "-bundle", tmp, "-detach=false", "-detach=true", "c1"], True),
                (["run", "-bundle", tmp, "--detach", "--no-detach", "c1"], False),
                (["run", "-bundle", tmp, "-no-detach", "-detach", "c1"], True),
                (["run", "-bundle", tmp, "--no-detach=false", "c1"], True),
                (["run", "-bundle", tmp, "--detach", "--no-detach=true", "c1"], False),
            ]
            for argv, expected in cases:
                parsed = parse_runsc_args(argv, "")
                assert parsed.start is not None
                self.assertEqual(parsed.start.run.detach, expected, f"argv={argv}")

            with self.assertRaises(UsageError):
                parse_runsc_args(["run", "-bundle", tmp, "--detach=maybe", "c1"], "")

        @click.command(name="sample", cls=GoFlagCommand)
        @click.option("--enabled", cls=GoBoolFlag, default=True)
        def sample_cmd(enabled: bool) -> bool:
            return enabled

        self.assertIs(invoke_click(sample_cmd, "sample", []), True)
        self.assertIs(invoke_click(sample_cmd, "sample", ["--enabled=false"]), False)
        self.assertIs(invoke_click(sample_cmd, "sample", ["--no-enabled"]), False)
        self.assertIs(
            invoke_click(sample_cmd, "sample", ["--enabled=false", "--enabled=true"]), True
        )

    def test_display_subcommands(self) -> None:
        serial, open_spec = parse_devtools_args(
            ["--device", "dev1", "display", "open", "cid-42", "--name", "gfxbench"]
        )
        self.assertEqual(serial, "dev1")
        assert isinstance(open_spec, DisplayCommandSpec)
        self.assertFalse(open_spec.close)
        self.assertEqual(open_spec.container_id, "cid-42")
        self.assertEqual(open_spec.container_name, "gfxbench")

        serial_single, open_single = parse_devtools_args(["display", "open", "-name=desk", "cid-7"])
        self.assertEqual(serial_single, "")
        assert isinstance(open_single, DisplayCommandSpec)
        self.assertFalse(open_single.close)
        self.assertEqual(open_single.container_id, "cid-7")
        self.assertEqual(open_single.container_name, "desk")

        _, close_spec = parse_devtools_args(["display", "close"])
        assert isinstance(close_spec, DisplayCommandSpec)
        self.assertTrue(close_spec.close)

        for bad in (
            ["display"],
            ["display", "open"],
            ["display", "open", "a", "b"],
            ["display", "close", "extra"],
        ):
            with self.assertRaises(UsageError):
                parse_devtools_args(bad)
