"""runsc profile, trace, export-metrics, metric-server, help platforms, and help syscalls."""

from __future__ import annotations

import re
from collections.abc import Sequence
from decimal import Decimal

from google.protobuf import empty_pb2, json_format
from rosetta.hosted import bindings_pb2, trace_pb2
from rosetta.runsc import runsc_pb2

from ..flags import FlagSet
from ..io_util import UsageError, message_of, out
from ..metrics import MetricServerConfig, validate_metric_server_config
from .runsc_types import ParsedCommand, help_aware, require_container_id

_PROFILE_KINDS: dict[str, int] = {
    "CPU": bindings_pb2.ProfileRequest.CPU,
    "HEAP": bindings_pb2.ProfileRequest.HEAP,
    "GOROUTINE": bindings_pb2.ProfileRequest.GOROUTINE,
    "BLOCK": bindings_pb2.ProfileRequest.BLOCK,
    "MUTEX": bindings_pb2.ProfileRequest.MUTEX,
    "TRACE": bindings_pb2.ProfileRequest.TRACE,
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


def parse_profile(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc profile",
        "runsc [全局选项] profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>",
    )
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if not pos:
        raise UsageError("runsc profile: 缺少采集类型")
    kind_name = pos[0]
    kind = _PROFILE_KINDS.get(kind_name.upper())
    if kind is None:
        raise UsageError(f'runsc profile: 未知采集类型 "{kind_name}"')

    if kind == bindings_pb2.ProfileRequest.HEAP:
        timing_usage = " [--delay <时长>]"
    elif kind == bindings_pb2.ProfileRequest.GOROUTINE:
        timing_usage = ""
    else:
        timing_usage = " [--duration <时长>]"

    sub = FlagSet(
        f"runsc profile {kind_name}",
        f"runsc profile {kind_name}{timing_usage} [--output <文件>] <容器 ID>",
    )
    has_duration = False
    if kind == bindings_pb2.ProfileRequest.HEAP:
        sub.string("delay", "0s", "采集前的等待时长")
    elif kind != bindings_pb2.ProfileRequest.GOROUTINE:
        has_duration = True
        sub.string("duration", "30s", "采集时长，例如 5s")
    sub.string("output", "", "写入 Mac 上的`文件`，默认写 stdout")

    sub_pos = help_aware(sub, lambda: sub.parse(pos[1:]))
    if sub_pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id(f"profile {kind_name}", sub_pos)

    nanos = 0
    if has_duration:
        raw = sub.get_string("duration")
        nanos = parse_go_duration_nanos(raw)
        if nanos <= 0:
            raise UsageError(f"runsc profile {kind_name}: 非法时长 {raw}")
    elif kind == bindings_pb2.ProfileRequest.HEAP:
        raw = sub.get_string("delay")
        nanos = parse_go_duration_nanos(raw)
        if nanos < 0:
            raise UsageError(f"runsc profile {kind_name}: 非法时长 {raw}")

    output = sub.get_string("output")
    return ParsedCommand(
        start=runsc_pb2.Start(
            profile=runsc_pb2.Profile(
                container_id=cid,
                request=bindings_pb2.ProfileRequest(
                    kind=kind,  # type: ignore[arg-type]
                    duration_nanos=nanos,
                ),
            )
        ),
        stdout_path=output if output else None,
    )


def parse_trace(args: Sequence[str]) -> ParsedCommand:
    usage = "runsc [全局选项] trace <create|delete|list|metadata|stream> [选项] <容器 ID>"
    if not args:
        raise UsageError("runsc trace: 缺子命令，使用 runsc trace --help")
    op = args[0]
    if op in ("--help", "-h", "-help"):
        out(FlagSet("runsc trace", usage).usage_text())
        return ParsedCommand(local=lambda: None)
    rest = args[1:]

    if op == "create":
        flags = FlagSet(
            "runsc trace create",
            "runsc [全局选项] trace create --config <Mac 文件> [--force] <容器 ID>",
        )
        flags.string("config", "", "Mac 上的 trace 会话 JSON `文件`")
        flags.bool("force", False, "替换同名 trace 会话")
        pos = help_aware(flags, lambda: flags.parse(rest))
        if pos is None:
            return ParsedCommand(local=lambda: None)
        cid = require_container_id("trace create", pos)
        config_path = flags.get_string("config")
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
            raise UsageError(
                f'runsc trace create: 解析 "{config_path}": {message_of(exc)}'
            ) from exc
        return ParsedCommand(
            start=runsc_pb2.Start(
                trace=runsc_pb2.Trace(
                    container_id=cid,
                    create=trace_pb2.TraceCreateRequest(
                        session=session_cfg,
                        force=flags.get_bool("force"),
                    ),
                )
            )
        )

    if op == "delete":
        flags = FlagSet(
            "runsc trace delete",
            "runsc [全局选项] trace delete --name <名称> <容器 ID>",
        )
        flags.string("name", "", "要删除的 trace 会话`名称`")
        pos = help_aware(flags, lambda: flags.parse(rest))
        if pos is None:
            return ParsedCommand(local=lambda: None)
        cid = require_container_id("trace delete", pos)
        name = flags.get_string("name")
        if name == "":
            raise UsageError("runsc trace delete: 需要 --name")
        return ParsedCommand(
            start=runsc_pb2.Start(trace=runsc_pb2.Trace(container_id=cid, delete_name=name))
        )

    if op in ("list", "metadata", "stream"):
        flags = FlagSet(f"runsc trace {op}", f"runsc [全局选项] trace {op} <容器 ID>")
        pos = help_aware(flags, lambda: flags.parse(rest))
        if pos is None:
            return ParsedCommand(local=lambda: None)
        cid = require_container_id(f"trace {op}", pos)
        if op == "list":
            trace_msg = runsc_pb2.Trace(container_id=cid, list=empty_pb2.Empty())
        elif op == "metadata":
            trace_msg = runsc_pb2.Trace(container_id=cid, metadata=empty_pb2.Empty())
        else:
            trace_msg = runsc_pb2.Trace(container_id=cid, stream=empty_pb2.Empty())
        return ParsedCommand(start=runsc_pb2.Start(trace=trace_msg))

    raise UsageError(f'runsc trace: 未知子命令 "{op}"')


def parse_metric_export(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc export-metrics",
        "runsc export-metrics [--exporter-prefix <前缀>] "
        "[--sandbox-metrics-filter <正则表达式>] <容器 ID>",
    )
    flags.string("exporter-prefix", "runsc_", "Prometheus 指标名前缀")
    flags.string("sandbox-metrics-filter", "", "按加前缀前的指标名匹配`正则表达式`")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    return ParsedCommand(
        start=runsc_pb2.Start(
            export_metrics=runsc_pb2.ExportMetrics(
                container_id=require_container_id("export-metrics", pos),
                prefix=flags.get_string("exporter-prefix"),
                filter=flags.get_string("sandbox-metrics-filter"),
            )
        )
    )


def parse_metric_server(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc metric-server",
        "runsc [全局选项] metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]",
    )
    flags.string("listen", "127.0.0.1:8080", "Mac 回环监听`地址`，端口 0 由系统分配")
    flags.string("exporter-prefix", "runsc_", "Prometheus 指标名前缀")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if pos:
        raise UsageError(f"runsc metric-server: 不接受位置参数，收到 [{' '.join(pos)}]")
    config = MetricServerConfig(
        address=flags.get_string("listen"),
        prefix=flags.get_string("exporter-prefix"),
    )
    validate_metric_server_config(config)
    return ParsedCommand(metric_server=config)


def parse_platforms(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc help platforms",
        "runsc [全局选项] help platforms\n列出 Android 运行时支持的 Sentry 平台。",
    )
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if pos:
        raise UsageError(f"runsc help platforms: 不接受位置参数，收到 [{' '.join(pos)}]")
    return ParsedCommand(start=runsc_pb2.Start(list_platforms=runsc_pb2.ListPlatforms()))


def parse_syscalls(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc help syscalls",
        "runsc help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] "
        "[--filename <Mac 文件>] <容器 ID>",
    )
    flags.string("os", "all", "筛选操作系统，例如 linux")
    flags.string("arch", "all", "筛选架构，例如 arm64")
    flags.string("format", "table", "输出格式：table、csv 或 json")
    flags.string("filename", "", "写入 Mac 上的`文件`，默认写 stdout")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("help syscalls", pos)
    raw_fmt = flags.get_string("format")
    upper = raw_fmt.upper()
    if upper == "TABLE":
        fmt = runsc_pb2.SyscallsRequest.TABLE
    elif upper == "CSV":
        fmt = runsc_pb2.SyscallsRequest.CSV
    elif upper == "JSON":
        fmt = runsc_pb2.SyscallsRequest.JSON
    else:
        raise UsageError(f'runsc help syscalls: 不支持的格式 "{raw_fmt}"')
    filename = flags.get_string("filename")
    return ParsedCommand(
        start=runsc_pb2.Start(
            syscalls=runsc_pb2.SyscallsRequest(
                container_id=cid,
                os=flags.get_string("os"),
                arch=flags.get_string("arch"),
                format=fmt,
            )
        ),
        stdout_path=filename if filename else None,
    )
