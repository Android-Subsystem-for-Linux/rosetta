"""CLI argument parsing, FlagSet, runsc subcommands, and Go duration unit tests."""

from __future__ import annotations

import json
import os
import tempfile
import unittest

from devtools_cli.cli import parse_root_args
from devtools_cli.commands.runsc import parse_runsc_args
from devtools_cli.commands.runsc_inspect import parse_go_duration_nanos
from devtools_cli.flags import FlagSet, HelpSignal
from devtools_cli.io_util import UsageError
from devtools_cli.spec import NETWORK_ANNOTATION


class CliTest(unittest.TestCase):
    def test_parse_root_args(self) -> None:
        with_flag = parse_root_args(
            ["--device", "abc123", "docker", "--context", "dev"], default_device="envdev"
        )
        self.assertEqual(with_flag.device, "abc123")
        self.assertEqual(with_flag.command, "docker")
        self.assertEqual(with_flag.args, ["--context", "dev"])

        with_env = parse_root_args(["runsc", "list", "--quiet"], default_device="envdev")
        self.assertEqual(with_env.device, "envdev")
        self.assertEqual(with_env.command, "runsc")
        self.assertEqual(with_env.args, ["list", "--quiet"])

        with self.assertRaises(UsageError):
            parse_root_args(["--device", "", "runsc", "list"], default_device="")
        with self.assertRaises(UsageError):
            parse_root_args([], default_device="")
        with self.assertRaises(UsageError):
            parse_root_args(["unknown"], default_device="")

    def test_flag_set_go_semantics(self) -> None:
        flags = FlagSet("runsc exec", "usage")
        flags.string("cwd", "", "")
        flags.variadic("env", "")
        flags.int("n", 3, "")
        flags.bool("flag", False, "")

        pos = flags.parse(
            ["-env", "A=1", "--env=B=2", "--n", "7", "--flag=false", "cid", "-env", "C=3"]
        )
        self.assertEqual(pos, ["cid", "-env", "C=3"])
        self.assertEqual(flags.get_all("env"), ["A=1", "B=2"])
        self.assertEqual(flags.get_int("n"), 7)
        self.assertFalse(flags.get_bool("flag"))

        with self.assertRaises(UsageError):
            flags.parse(["--n", "abc"])
        with self.assertRaises(UsageError):
            flags.parse(["--nope"])
        with self.assertRaises(UsageError):
            flags.parse(["--cwd"])
        with self.assertRaises(HelpSignal):
            flags.parse(["--help"])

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
                parse_runsc_args(["--network", "host", "list"], "")
            with self.assertRaises(UsageError):
                parse_runsc_args(["run", "--bundle", tmp, "bad/id"], "")

    def test_exec_and_kill_linux_signal(self) -> None:
        exec_cmd = parse_runsc_args(
            ["exec", "--cwd", "/work", "--env", "K=1", "--env", "M=2", "c1", "--", "sh", "-c", "id"],
            "",
        )
        assert exec_cmd.start is not None
        self.assertEqual(exec_cmd.start.WhichOneof("command"), "exec")
        req = exec_cmd.start.exec.request
        self.assertEqual(req.WhichOneof("process"), "overrides")
        self.assertEqual(req.overrides.cwd, "/work")
        self.assertEqual(list(req.overrides.env), ["K=1", "M=2"])
        self.assertEqual(list(req.overrides.argv), ["sh", "-c", "id"])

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
        self.assertEqual(parse_go_duration_nanos("1m30s"), 90_000_000_000)
        self.assertEqual(parse_go_duration_nanos("10µs"), 10_000)
        self.assertEqual(parse_go_duration_nanos("0"), 0)
        with self.assertRaises(UsageError):
            parse_go_duration_nanos("30")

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
