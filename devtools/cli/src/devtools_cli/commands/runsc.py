"""runsc top-level dispatcher, global flags, and session/file execution."""

from __future__ import annotations

import os
import sys
from collections.abc import Sequence

from rosetta.runsc import runsc_pb2

from .._version import REVISION
from ..flags import FlagSet, HelpSignal
from ..io_util import DevToolsError, UsageError, err_bytes, message_of, out, out_bytes, out_line
from ..metrics import start_metric_server
from ..platform_util import CancelToken
from ..session import EdgeSession, EdgeSessionOptions
from ..spec import parse_network_mode
from .runsc_inspect import (
    parse_metric_export,
    parse_metric_server,
    parse_platforms,
    parse_profile,
    parse_syscalls,
    parse_trace,
)
from .runsc_lifecycle import (
    parse_cgroup_control,
    parse_checkpoint,
    parse_control,
    parse_cpu_features,
    parse_create,
    parse_debug,
    parse_events,
    parse_exec,
    parse_features,
    parse_kill,
    parse_list,
    parse_ps,
    parse_read,
    parse_restore,
    parse_run,
    parse_update,
    parse_usage,
)
from .runsc_port_forward import parse_port_forward, run_port_forward
from .runsc_spec import parse_do, parse_sandbox_exec, parse_spec, parse_statefile
from .runsc_types import ParseContext, ParsedCommand, help_aware

_OCI_SPEC_VERSION = "1.3.0"

_ROOT_USAGE = """runsc [--network sandbox|none] <命令> [选项] [参数]
runsc --version

命令:
  spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]
  do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]
  sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] <程序> [参数...]
  run [--bundle <目录>] [--detach] <容器 ID>
  create [--bundle <目录>] <容器 ID>
  start <容器 ID>
  exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]
  port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口
  checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>
  restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>
  statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>
  kill [--all] <容器 ID> [信号]
  state | delete | pause | resume | wait <容器 ID>
  ps [--format table|json] <容器 ID>
  usage [--full] <容器 ID>
  events [--stats] [--interval <秒>] <容器 ID>
  read-control <容器 ID> <控制器> <cgroup 路径> <文件名>
  write-control <容器 ID> <控制器> <cgroup 路径> <文件名> <值>
  update --pids-limit <上限> <容器 ID>
  read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>
  debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>
  profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>
  trace <create|delete|list|metadata|stream> [选项] <容器 ID>
  metric-metadata <容器 ID>
  export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 ID>
  metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]
  features
  cpu-features [--bitmask] <容器 ID>
  list [--quiet] [--format text|json]
  help platforms
  help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <容器 ID>
  help [命令]
  flags

全局选项必须放在子命令前，子命令选项必须放在容器 ID 前。
使用 runsc <命令> --help 查看命令帮助。"""


class _RawStdinInput:
    """Reads directly from fd 0 via os.read so interactive pipes never block waiting for 16 KiB."""

    def __init__(self) -> None:
        self._fd = sys.stdin.fileno()

    def read(self, size: int) -> bytes:
        while True:
            try:
                return os.read(self._fd, size)
            except InterruptedError:
                continue
            except OSError:
                return b""


def parse_runsc_args(args: Sequence[str], serial: str) -> ParsedCommand:
    root = FlagSet("runsc", _ROOT_USAGE)
    root.bool("version", False, "显示本机 runsc 的源码版本和 OCI 规范版本")
    network = ""

    def _set_network(value: str) -> None:
        nonlocal network
        parse_network_mode(value)
        network = value

    root.func(
        "network",
        "新容器的网络：sandbox 经 NAT 网关出网，none 只有回环；缺省按 OCI annotation，没有时为 sandbox",
        _set_network,
    )

    try:
        rest = root.parse(args)
    except HelpSignal:
        return ParsedCommand(local=lambda: out(root.usage_text()))

    if root.get_bool("version"):

        def _print_version() -> None:
            out_line(f"runsc version rosetta {REVISION}")
            out_line(f"spec: {_OCI_SPEC_VERSION}")

        return ParsedCommand(local=_print_version)

    if not rest:
        raise UsageError("runsc: 缺子命令；使用 runsc --help 查看用法")

    name = rest[0]
    sub: list[str] = rest[1:]
    if name == "help":
        if sub and sub[0] == "platforms":
            return parse_platforms(sub[1:])
        if sub and sub[0] == "syscalls":
            return parse_syscalls(sub[1:])
        if len(sub) > 1:
            raise UsageError(f"runsc help: 至多指定一个命令，收到 [{' '.join(sub)}]")
        if not sub:
            return ParsedCommand(local=lambda: out(root.usage_text()))
        name = sub[0]
        sub = ["--help"]

    ctx = ParseContext(network=network, serial=serial)
    return _parse_subcommand(name, sub, root, ctx)


def run_runsc(args: Sequence[str], serial: str, cancel: CancelToken) -> int:
    parsed = parse_runsc_args(args, serial)
    if parsed.local is not None:
        parsed.local()
        return 0
    if parsed.metric_server is not None:
        return start_metric_server(parsed.metric_server, serial, cancel)
    if parsed.port_forward is not None:
        assert parsed.start is not None
        return run_port_forward(parsed.start, parsed.port_forward, serial, cancel)
    assert parsed.start is not None
    if parsed.stdout_path is not None:
        return _run_session_to_file(
            parsed.start, serial, parsed.stdout_path, cancel, parsed.retained_id
        )
    code = _run_session(parsed.start, serial, cancel)
    if code == 0 and parsed.retained_id:
        out_line(parsed.retained_id)
    return code


def _parse_subcommand(
    name: str,
    args: Sequence[str],
    global_flags: FlagSet,
    ctx: ParseContext,
) -> ParsedCommand:
    if name == "flags":
        return _parse_flags_command(args, global_flags)
    if name == "spec":
        return parse_spec(args)
    if name == "do":
        return parse_do(args, ctx)
    if name == "sandboxexec":
        return parse_sandbox_exec(args, ctx)
    if name == "statefile":
        return parse_statefile(args)
    if name == "run":
        return parse_run(args, ctx)
    if name == "create":
        return parse_create(args, ctx)
    if name == "checkpoint":
        return parse_checkpoint(args)
    if name == "restore":
        return parse_restore(args, ctx)
    if name == "exec":
        return parse_exec(args)
    if name == "port-forward":
        return parse_port_forward(args)
    if name == "kill":
        return parse_kill(args)
    if name == "ps":
        return parse_ps(args)
    if name == "usage":
        return parse_usage(args)
    if name == "events":
        return parse_events(args)
    if name == "features":
        return parse_features(args)
    if name == "cpu-features":
        return parse_cpu_features(args)
    if name == "update":
        return parse_update(args)
    if name == "read":
        return parse_read(args)
    if name == "debug":
        return parse_debug(args)
    if name == "profile":
        return parse_profile(args)
    if name == "trace":
        return parse_trace(args)
    if name == "export-metrics":
        return parse_metric_export(args)
    if name == "metric-server":
        return parse_metric_server(args)
    if name == "read-control":
        return parse_cgroup_control("read-control", args)
    if name == "write-control":
        return parse_cgroup_control("write-control", args)
    if name == "list":
        return parse_list(args)
    if name == "start":
        return parse_control("start", args)
    if name == "state":
        return parse_control("state", args)
    if name == "delete":
        return parse_control("delete", args)
    if name == "pause":
        return parse_control("pause", args)
    if name == "resume":
        return parse_control("resume", args)
    if name == "wait":
        return parse_control("wait", args)
    if name == "metric-metadata":
        return parse_control("metric-metadata", args)
    raise UsageError(f'runsc: 未知子命令 "{name}"')


def _parse_flags_command(args: Sequence[str], global_flags: FlagSet) -> ParsedCommand:
    flags = FlagSet("runsc flags", "runsc flags\n列出本机 runsc 的全局选项。")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if pos:
        raise UsageError(f"runsc flags: 不接受位置参数，收到 [{' '.join(pos)}]")
    return ParsedCommand(local=lambda: out(global_flags.options_text()))


def _run_session(start: runsc_pb2.Start, serial: str, cancel: CancelToken) -> int:
    session = EdgeSession(
        EdgeSessionOptions(
            start=start,
            serial=serial,
            input_source=_RawStdinInput(),
            write_stdout=out_bytes,
            write_stderr=err_bytes,
        )
    )
    return session.run(cancel)


def _run_session_to_file(
    start: runsc_pb2.Start,
    serial: str,
    file_path: str,
    cancel: CancelToken,
    retained_id: str | None,
) -> int:
    try:
        fd = os.open(file_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
    except OSError as exc:
        raise DevToolsError(f"runsc: {message_of(exc)}") from exc

    with os.fdopen(fd, "wb") as fp:

        def _write(data: bytes) -> None:
            fp.write(data)
            fp.flush()

        session = EdgeSession(
            EdgeSessionOptions(
                start=start,
                serial=serial,
                input_source=_RawStdinInput(),
                write_stdout=_write,
                write_stderr=err_bytes,
            )
        )
        code = session.run(cancel)
        if code == 0 and retained_id:
            _write((retained_id + "\n").encode("utf-8"))
        return code
