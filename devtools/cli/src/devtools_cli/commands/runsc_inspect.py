"""Click commands for runsc profile, trace, export-metrics, metric-server, and help."""

from __future__ import annotations

import re
from decimal import Decimal
from typing import override

import click
from google.protobuf import empty_pb2, json_format
from rosetta.hosted import bindings_pb2, trace_pb2
from rosetta.runsc import runsc_pb2

from ..click_go import GoBoolFlag, GoFlagCommand, GoFlagGroup, emit_help
from ..io_util import UsageError, message_of
from ..metrics import MetricServerConfig, validate_metric_server_config
from .runsc_types import ParsedCommand, require_container_id

_PROFILE_KINDS: dict[str, int] = {
    "cpu": bindings_pb2.ProfileRequest.CPU,
    "heap": bindings_pb2.ProfileRequest.HEAP,
    "goroutine": bindings_pb2.ProfileRequest.GOROUTINE,
    "block": bindings_pb2.ProfileRequest.BLOCK,
    "mutex": bindings_pb2.ProfileRequest.MUTEX,
    "trace": bindings_pb2.ProfileRequest.TRACE,
}

_GO_DURATION_SYNTAX = re.compile(
    r"^[+-]?(?:0|(?:(?:\d+(?:\.\d+)?|\.\d+)(?:ns|us|µs|μs|ms|s|m|h))+)$"
)
_GO_DURATION_PART = re.compile(r"(\d+(?:\.\d+)?|\.\d+)(ns|us|µs|μs|ms|s|m|h)")
_UNIT_NANOS: dict[str, int] = {
    "ns": 1,
    "us": 1_000,
    "µs": 1_000,
    "μs": 1_000,
    "ms": 1_000_000,
    "s": 1_000_000_000,
    "m": 60_000_000_000,
    "h": 3_600_000_000_000,
}


def parse_go_duration_nanos(raw: str) -> int:
    """Strictly parse Go time.ParseDuration syntax into integer nanoseconds."""
    if not _GO_DURATION_SYNTAX.match(raw):
        raise UsageError(f'invalid duration "{raw}"')
    if raw in ("0", "+0", "-0"):
        return 0
    neg = raw.startswith("-")
    body = raw[1:] if raw[0] in "+-" else raw
    total = Decimal(0)
    for num_str, unit in _GO_DURATION_PART.findall(body):
        total += Decimal(num_str) * _UNIT_NANOS[unit]
    nanos = int(round(total))
    return -nanos if neg else nanos


class _CaseInsensitiveProfileGroup(GoFlagGroup):
    @override
    def get_command(self, ctx: click.Context, cmd_name: str) -> click.Command | None:
        return super().get_command(ctx, cmd_name.lower())


def _make_profile_subcommand(kind_name: str, kind_enum: int) -> click.Command:
    if kind_enum == bindings_pb2.ProfileRequest.HEAP:

        @click.command(name=kind_name, cls=GoFlagCommand, help="采集 Sentry Go heap profile。")
        @click.option("--delay", default="0s", show_default=True, help="采集前的等待时长")
        @click.option("--output", default="", help="写入 Mac 上的文件，默认写 stdout")
        @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
        def _heap_cmd(delay: str, output: str, pos: tuple[str, ...]) -> ParsedCommand:
            cid = require_container_id("profile heap", pos)
            nanos = parse_go_duration_nanos(delay)
            if nanos < 0:
                raise UsageError(f"runsc profile heap: 非法时长 {delay}")
            return ParsedCommand(
                start=runsc_pb2.Start(
                    profile=runsc_pb2.Profile(
                        container_id=cid,
                        request=bindings_pb2.ProfileRequest(
                            kind=kind_enum,  # type: ignore[arg-type]
                            duration_nanos=nanos,
                        ),
                    )
                ),
                stdout_path=output or None,
            )

        return _heap_cmd

    if kind_enum == bindings_pb2.ProfileRequest.GOROUTINE:

        @click.command(name=kind_name, cls=GoFlagCommand, help="采集 Sentry Go goroutine profile。")
        @click.option("--output", default="", help="写入 Mac 上的文件，默认写 stdout")
        @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
        def _goroutine_cmd(output: str, pos: tuple[str, ...]) -> ParsedCommand:
            cid = require_container_id("profile goroutine", pos)
            return ParsedCommand(
                start=runsc_pb2.Start(
                    profile=runsc_pb2.Profile(
                        container_id=cid,
                        request=bindings_pb2.ProfileRequest(
                            kind=kind_enum,  # type: ignore[arg-type]
                            duration_nanos=0,
                        ),
                    )
                ),
                stdout_path=output or None,
            )

        return _goroutine_cmd

    @click.command(name=kind_name, cls=GoFlagCommand, help=f"采集 Sentry Go {kind_name} profile。")
    @click.option("--duration", default="30s", show_default=True, help="采集时长，例如 5s")
    @click.option("--output", default="", help="写入 Mac 上的文件，默认写 stdout")
    @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
    def _timed_cmd(duration: str, output: str, pos: tuple[str, ...]) -> ParsedCommand:
        cid = require_container_id(f"profile {kind_name}", pos)
        nanos = parse_go_duration_nanos(duration)
        if nanos <= 0:
            raise UsageError(f"runsc profile {kind_name}: 非法时长 {duration}")
        return ParsedCommand(
            start=runsc_pb2.Start(
                profile=runsc_pb2.Profile(
                    container_id=cid,
                    request=bindings_pb2.ProfileRequest(
                        kind=kind_enum,  # type: ignore[arg-type]
                        duration_nanos=nanos,
                    ),
                )
            ),
            stdout_path=output or None,
        )

    return _timed_cmd


@click.group(
    name="profile",
    cls=_CaseInsensitiveProfileGroup,
    invoke_without_command=True,
    help="采集容器 Sentry 的 Go 运行时 profile / trace 数据。",
)
@click.pass_context
def profile_group(ctx: click.Context) -> ParsedCommand | None:
    if ctx.invoked_subcommand is None:
        raise UsageError("runsc profile: 缺少采集类型")
    return None


for _k_name, _k_enum in _PROFILE_KINDS.items():
    profile_group.add_command(_make_profile_subcommand(_k_name, _k_enum))


@click.group(
    name="trace",
    cls=GoFlagGroup,
    invoke_without_command=True,
    help="管理目标容器 Sentry 的 gVisor seccheck 事件会话。",
)
@click.pass_context
def trace_group(ctx: click.Context) -> ParsedCommand | None:
    if ctx.invoked_subcommand is None:
        raise UsageError("runsc trace: 缺子命令，使用 runsc trace --help")
    return None


@trace_group.command(name="create", cls=GoFlagCommand, help="创建 trace 会话。")
@click.option("--config", "config_path", default="", help="Mac 上的 trace 会话 JSON 文件")
@click.option("--force", cls=GoBoolFlag, default=False, help="替换同名 trace 会话")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def trace_create_cmd(config_path: str, force: bool, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("trace create", pos)
    if config_path == "":
        raise UsageError("runsc trace create: 需要 --config")
    try:
        with open(config_path, "r", encoding="utf-8") as f:
            text = f.read()
    except OSError as exc:
        raise UsageError(f"runsc trace create: {message_of(exc)}") from exc
    session_cfg = trace_pb2.TraceSessionConfig()
    try:
        json_format.Parse(text, session_cfg, ignore_unknown_fields=False)
    except Exception as exc:
        raise UsageError(f'runsc trace create: 解析 "{config_path}": {message_of(exc)}') from exc
    return ParsedCommand(
        start=runsc_pb2.Start(
            trace=runsc_pb2.Trace(
                container_id=cid,
                create=trace_pb2.TraceCreateRequest(session=session_cfg, force=force),
            )
        )
    )


@trace_group.command(name="delete", cls=GoFlagCommand, help="删除指定名称的 trace 会话。")
@click.option("--name", default="", help="要删除的 trace 会话名称")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def trace_delete_cmd(name: str, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("trace delete", pos)
    if name == "":
        raise UsageError("runsc trace delete: 需要 --name")
    return ParsedCommand(
        start=runsc_pb2.Start(trace=runsc_pb2.Trace(container_id=cid, delete_name=name))
    )


def _make_trace_simple_cmd(op: str) -> click.Command:
    @click.command(name=op, cls=GoFlagCommand, help=f"执行 trace {op}。")
    @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
    def _cmd(pos: tuple[str, ...]) -> ParsedCommand:
        cid = require_container_id(f"trace {op}", pos)
        if op == "list":
            trace_msg = runsc_pb2.Trace(container_id=cid, list=empty_pb2.Empty())
        elif op == "metadata":
            trace_msg = runsc_pb2.Trace(container_id=cid, metadata=empty_pb2.Empty())
        else:
            trace_msg = runsc_pb2.Trace(container_id=cid, stream=empty_pb2.Empty())
        return ParsedCommand(start=runsc_pb2.Start(trace=trace_msg))

    return _cmd


for _trace_op in ("list", "metadata", "stream"):
    trace_group.add_command(_make_trace_simple_cmd(_trace_op))


@click.command(name="export-metrics", cls=GoFlagCommand, help="按 Prometheus 文本格式导出容器指标。")
@click.option("--exporter-prefix", default="runsc_", show_default=True, help="Prometheus 指标名前缀")
@click.option("--sandbox-metrics-filter", default="", help="按加前缀前的指标名匹配正则表达式")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def export_metrics_cmd(
    exporter_prefix: str,
    sandbox_metrics_filter: str,
    pos: tuple[str, ...],
) -> ParsedCommand:
    return ParsedCommand(
        start=runsc_pb2.Start(
            export_metrics=runsc_pb2.ExportMetrics(
                container_id=require_container_id("export-metrics", pos),
                prefix=exporter_prefix,
                filter=sandbox_metrics_filter,
            )
        )
    )


@click.command(name="metric-server", cls=GoFlagCommand, help="在宿主机回环聚合全设备容器指标。")
@click.option(
    "--listen",
    default="127.0.0.1:8080",
    show_default=True,
    help="Mac 回环监听地址，端口 0 由系统分配",
)
@click.option("--exporter-prefix", default="runsc_", show_default=True, help="Prometheus 指标名前缀")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def metric_server_cmd(
    listen: str,
    exporter_prefix: str,
    pos: tuple[str, ...],
) -> ParsedCommand:
    if pos:
        raise UsageError(f"runsc metric-server: 不接受位置参数，收到 [{' '.join(pos)}]")
    config = MetricServerConfig(address=listen, prefix=exporter_prefix)
    validate_metric_server_config(config)
    return ParsedCommand(metric_server=config)


@click.command(name="platforms", cls=GoFlagCommand, help="列出 Android 运行时支持的 Sentry 平台。")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def platforms_cmd(pos: tuple[str, ...]) -> ParsedCommand:
    if pos:
        raise UsageError(f"runsc help platforms: 不接受位置参数，收到 [{' '.join(pos)}]")
    return ParsedCommand(start=runsc_pb2.Start(list_platforms=runsc_pb2.ListPlatforms()))


@click.command(name="syscalls", cls=GoFlagCommand, help="查询目标容器 Sentry 的 syscall 兼容表。")
@click.option("--os", "os_name", default="all", show_default=True, help="筛选操作系统，例如 linux")
@click.option("--arch", default="all", show_default=True, help="筛选架构，例如 arm64")
@click.option("--format", "fmt_raw", default="table", show_default=True, help="输出格式：table、csv 或 json")
@click.option("--filename", default="", help="写入 Mac 上的文件，默认写 stdout")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def syscalls_cmd(
    os_name: str,
    arch: str,
    fmt_raw: str,
    filename: str,
    pos: tuple[str, ...],
) -> ParsedCommand:
    cid = require_container_id("help syscalls", pos)
    upper = fmt_raw.upper()
    if upper == "TABLE":
        fmt = runsc_pb2.SyscallsRequest.TABLE
    elif upper == "CSV":
        fmt = runsc_pb2.SyscallsRequest.CSV
    elif upper == "JSON":
        fmt = runsc_pb2.SyscallsRequest.JSON
    else:
        raise UsageError(f'runsc help syscalls: 不支持的格式 "{fmt_raw}"')
    return ParsedCommand(
        start=runsc_pb2.Start(
            syscalls=runsc_pb2.SyscallsRequest(
                container_id=cid,
                os=os_name,
                arch=arch,
                format=fmt,
            )
        ),
        stdout_path=filename or None,
    )


def make_help_group(parent_group: click.Group) -> click.Group:
    """Build `runsc help` handling `platforms`, `syscalls`, and `<subcommand>` help."""

    class _RunscHelpGroup(GoFlagGroup):
        @override
        def resolve_command(
            self,
            ctx: click.Context,
            args: list[str],
        ) -> tuple[str | None, click.Command | None, list[str]]:
            if not args:
                return None, None, []
            first = args[0]
            if first in ("platforms", "syscalls"):
                return super().resolve_command(ctx, args)
            if len(args) > 1:
                raise UsageError(f"runsc help: 至多指定一个命令，收到 [{' '.join(args)}]")
            target = parent_group.get_command(ctx, first)
            if target is None:
                raise UsageError(f'runsc: 未知子命令 "{first}"')

            @click.command(name=first, cls=GoFlagCommand)
            def _show_target_help() -> ParsedCommand:
                return ParsedCommand(local=lambda: emit_help(target, f"runsc {first}"))

            return first, _show_target_help, []

    @click.group(
        name="help",
        cls=_RunscHelpGroup,
        invoke_without_command=True,
        help="查看命令帮助，或查询 platforms / syscalls。",
    )
    @click.pass_context
    def _help_group(ctx: click.Context) -> ParsedCommand | None:
        if ctx.invoked_subcommand is None:
            return ParsedCommand(local=lambda: emit_help(parent_group, "runsc"))
        return None

    _help_group.add_command(platforms_cmd)
    _help_group.add_command(syscalls_cmd)
    return _help_group


INSPECT_COMMANDS: tuple[click.Command, ...] = (
    profile_group,
    trace_group,
    export_metrics_cmd,
    metric_server_cmd,
)
