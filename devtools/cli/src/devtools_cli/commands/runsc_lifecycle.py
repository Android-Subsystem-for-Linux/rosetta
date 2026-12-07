"""runsc container lifecycle, control, exec, kill, cgroup, debug, and query subcommands."""

from __future__ import annotations

import posixpath
import re
from collections.abc import Sequence
from typing import Literal

from rosetta.hosted import bindings_pb2
from rosetta.runsc import runsc_pb2

from ..flags import FlagSet
from ..io_util import UsageError, message_of
from ..spec import absolute_path, apply_network_to_bundle_json, read_bundle_config
from .runsc_types import ParseContext, ParsedCommand, help_aware, require_container_id

_CONTAINER_ID_RE = re.compile(r"^[\w+.-]+$")
_DIGITS_RE = re.compile(r"^\d+$")
_INT32_MAX = 2147483647

# Guest signals always use Linux generic ABI numbers (1..64), never host OS signal numbers.
_LINUX_SIGNALS = (
    "",
    "SIGHUP",
    "SIGINT",
    "SIGQUIT",
    "SIGILL",
    "SIGTRAP",
    "SIGABRT",
    "SIGBUS",
    "SIGFPE",
    "SIGKILL",
    "SIGUSR1",
    "SIGSEGV",
    "SIGUSR2",
    "SIGPIPE",
    "SIGALRM",
    "SIGTERM",
    "SIGSTKFLT",
    "SIGCHLD",
    "SIGCONT",
    "SIGSTOP",
    "SIGTSTP",
    "SIGTTIN",
    "SIGTTOU",
    "SIGURG",
    "SIGXCPU",
    "SIGXFSZ",
    "SIGVTALRM",
    "SIGPROF",
    "SIGWINCH",
    "SIGIO",
    "SIGPWR",
    "SIGSYS",
)


def _read_bundle(
    cmd: str,
    bundle: str,
    pos: Sequence[str],
    network: str,
) -> runsc_pb2.ContainerConfig:
    cid = require_container_id(cmd, pos)
    if not _CONTAINER_ID_RE.match(cid):
        raise UsageError(f'runsc {cmd}: 容器 ID "{cid}" 只能由字母、数字和 _+.- 组成')
    bundle_dir = absolute_path(bundle)
    try:
        _, raw_text = read_bundle_config(bundle_dir)
        spec_json = raw_text if network == "" else apply_network_to_bundle_json(raw_text, network)
        return runsc_pb2.ContainerConfig(
            container_id=cid,
            spec_json=spec_json,
            bundle_path=bundle_dir,
        )
    except Exception as exc:
        raise UsageError(f"runsc {cmd}: {message_of(exc)}") from exc


def parse_run(args: Sequence[str], ctx: ParseContext) -> ParsedCommand:
    flags = FlagSet("runsc run", "runsc [全局选项] run [--bundle <目录>] [--detach] <容器 ID>")
    flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`")
    flags.bool("detach", False, "启动后立即返回并保留容器；stdin EOF，输出由 Android 丢弃")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    container = _read_bundle("run", flags.get_string("bundle"), pos, ctx.network)
    return ParsedCommand(
        start=runsc_pb2.Start(
            run=runsc_pb2.Run(container=container, detach=flags.get_bool("detach"))
        )
    )


def parse_create(args: Sequence[str], ctx: ParseContext) -> ParsedCommand:
    flags = FlagSet("runsc create", "runsc [全局选项] create [--bundle <目录>] <容器 ID>")
    flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    container = _read_bundle("create", flags.get_string("bundle"), pos, ctx.network)
    return ParsedCommand(start=runsc_pb2.Start(create=container))


def parse_checkpoint(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc checkpoint",
        "runsc [全局选项] checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>",
    )
    flags.string("image-path", "", "Android 上保存 checkpoint 镜像的绝对路径`目录`")
    flags.bool("leave-running", False, "保存后容器继续运行；缺省时容器随后退出")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("checkpoint", pos)
    image_path = flags.get_string("image-path")
    if image_path == "":
        raise UsageError("runsc checkpoint: 缺 --image-path")
    return ParsedCommand(
        start=runsc_pb2.Start(
            checkpoint=runsc_pb2.Checkpoint(
                container_id=cid,
                image_path=image_path,
                leave_running=flags.get_bool("leave-running"),
            )
        )
    )


def parse_restore(args: Sequence[str], ctx: ParseContext) -> ParsedCommand:
    flags = FlagSet(
        "runsc restore",
        "runsc [全局选项] restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>",
    )
    flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`")
    flags.string("image-path", "", "Android 上保存 checkpoint 镜像的绝对路径`目录`")
    flags.bool("detach", False, "恢复后立即返回并保留容器；stdin EOF，输出由 Android 丢弃")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    image_path = flags.get_string("image-path")
    if image_path == "":
        raise UsageError("runsc restore: 缺 --image-path")
    container = _read_bundle("restore", flags.get_string("bundle"), pos, ctx.network)
    return ParsedCommand(
        start=runsc_pb2.Start(
            restore=runsc_pb2.Restore(
                container=container,
                image_path=image_path,
                detach=flags.get_bool("detach"),
            )
        )
    )


def parse_exec(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc exec",
        "runsc [全局选项] exec [--cwd <guest 目录>] [--env <名称=值>]... "
        "<容器 ID> [--] <命令> [参数...]",
    )
    cwd = ""

    def _set_cwd(directory: str) -> None:
        nonlocal cwd
        if not posixpath.isabs(directory):
            raise ValueError(f'guest 工作目录 "{directory}" 不是绝对路径')
        cwd = directory

    flags.func("cwd", "覆盖 guest 工作目录（绝对路径）", _set_cwd)
    flags.variadic("env", "添加或覆盖环境变量`名称=值`，可重复指定")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)

    envs = flags.get_all("env")
    for entry in envs:
        if entry.find("=") <= 0:
            raise UsageError("runsc exec: 环境变量应为名称=值")
    if not pos or pos[0] == "":
        raise UsageError(f"runsc exec: 缺容器 ID，收到 [{' '.join(pos)}]")

    cid = pos[0]
    index = 1
    if index < len(pos) and pos[index] == "--":
        index += 1
    if index >= len(pos):
        raise UsageError(f'runsc exec: 容器 "{cid}" 缺命令')

    return ParsedCommand(
        start=runsc_pb2.Start(
            exec=runsc_pb2.Exec(
                container_id=cid,
                request=bindings_pb2.ExecRequest(
                    overrides=bindings_pb2.ExecOverrides(
                        argv=pos[index:],
                        cwd=cwd,
                        env=envs,
                    )
                ),
            )
        )
    )


def _parse_linux_signal(value: str) -> int:
    if _DIGITS_RE.match(value):
        numeric = int(value, 10)
        if 0 < numeric < 65:
            return numeric
    upper = value.upper()
    name = upper if upper.startswith("SIG") else f"SIG{upper}"
    try:
        idx = _LINUX_SIGNALS.index(name)
        if idx > 0:
            return idx
    except ValueError:
        pass
    raise UsageError(f'runsc kill: 非法信号 "{value}"')


def parse_kill(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc kill", "runsc [全局选项] kill [--all] <容器 ID> [信号，默认 TERM]")
    flags.bool("all", False, "向容器内全部进程发送信号")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if len(pos) == 0 or len(pos) > 2 or pos[0] == "":
        raise UsageError(f"runsc kill: 需要容器 ID 和可选信号，收到 [{' '.join(pos)}]")
    sig_num = _parse_linux_signal(pos[1]) if len(pos) == 2 else 15
    return ParsedCommand(
        start=runsc_pb2.Start(
            kill=runsc_pb2.Kill(
                container_id=pos[0],
                all=flags.get_bool("all"),
                signal=sig_num,
            )
        )
    )


def parse_ps(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc ps", "runsc [全局选项] ps [--format table|json] <容器 ID>")
    flags.string("format", "table", "输出格式: table 或 json(PID 数组)")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("ps", pos)
    raw = flags.get_string("format")
    if raw == "table":
        fmt = runsc_pb2.Ps.TABLE
    elif raw == "json":
        fmt = runsc_pb2.Ps.JSON
    else:
        raise UsageError(f'runsc ps: 不支持的格式 "{raw}"')
    return ParsedCommand(start=runsc_pb2.Start(ps=runsc_pb2.Ps(container_id=cid, format=fmt)))


def parse_usage(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc usage", "runsc [全局选项] usage [--full] <容器 ID>")
    flags.bool("full", False, "按类别采集详细的内存用量")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    return ParsedCommand(
        start=runsc_pb2.Start(
            memory_usage=runsc_pb2.MemoryUsageRequest(
                container_id=require_container_id("usage", pos),
                full=flags.get_bool("full"),
            )
        )
    )


def parse_events(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc events", "runsc [全局选项] events [--stats] [--interval <秒>] <容器 ID>")
    flags.bool("stats", False, "采集一次统计后退出")
    flags.int("interval", 5, "持续输出时的采集间隔，单位秒")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("events", pos)
    interval = flags.get_int("interval")
    if interval <= 0 or interval > _INT32_MAX:
        raise UsageError(f"runsc events: 非法采集间隔 {interval} 秒")
    return ParsedCommand(
        start=runsc_pb2.Start(
            events=runsc_pb2.Events(
                container_id=cid,
                stats=flags.get_bool("stats"),
                interval_seconds=interval,
            )
        )
    )


def parse_features(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc features", "runsc [全局选项] features\n输出 Android 运行时的 OCI 能力 JSON。")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if pos:
        raise UsageError(f"runsc features: 不接受位置参数，收到 [{' '.join(pos)}]")
    return ParsedCommand(start=runsc_pb2.Start(features=runsc_pb2.FeaturesRequest()))


def parse_cpu_features(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc cpu-features", "runsc cpu-features [--bitmask] <容器 ID>")
    flags.bool("bitmask", False, "输出逗号分隔的十六进制 uint32 位图")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    return ParsedCommand(
        start=runsc_pb2.Start(
            cpu_features=runsc_pb2.CpuFeaturesRequest(
                container_id=require_container_id("cpu-features", pos),
                bitmask=flags.get_bool("bitmask"),
            )
        )
    )


def parse_update(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc update", "runsc [全局选项] update --pids-limit <上限> <容器 ID>")
    flags.int("pids-limit", 0, "guest cgroup v2 子组的进程与线程总数上限（正整数）")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("update", pos)
    limit = flags.get_int("pids-limit")
    if limit <= 0:
        raise UsageError(f"runsc update: --pids-limit 须为正整数，收到 {limit}")
    return ParsedCommand(
        start=runsc_pb2.Start(
            update_pids_limit=runsc_pb2.UpdatePidsLimit(container_id=cid, limit=limit)
        )
    )


def parse_read(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc read",
        "runsc [全局选项] read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>",
    )
    flags.int("offset", 0, "从文件的此字节偏移开始")
    flags.int("size", 0, "最多读取的字节数，0 表示读到 EOF")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if len(pos) != 2 or pos[0] == "" or not posixpath.isabs(pos[1]):
        raise UsageError(f"runsc read: 需要容器 ID 和 guest 绝对路径，收到 [{' '.join(pos)}]")
    offset = flags.get_int("offset")
    size = flags.get_int("size")
    if offset < 0 or size < 0:
        raise UsageError(f"runsc read: 偏移和长度须为非负整数，收到 {offset}、{size}")
    return ParsedCommand(
        start=runsc_pb2.Start(
            read_file=runsc_pb2.ReadFile(
                container_id=pos[0],
                path=pos[1],
                offset=offset,
                size=size,
            )
        )
    )


def parse_debug(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc debug",
        "runsc [全局选项] debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>",
    )
    flags.bool("stacks", False, "输出 Sentry 的 Go goroutine 栈")
    flags.bool("ps", False, "输出 guest 进程表")
    log_level_box: list[int | None] = [None]

    def _set_level(raw: str) -> None:
        low = raw.lower()
        if low in ("warning", "0"):
            log_level_box[0] = 0
        elif low in ("info", "1"):
            log_level_box[0] = 1
        elif low in ("debug", "2"):
            log_level_box[0] = 2
        else:
            raise ValueError(f'不支持的日志级别 "{raw}"')

    flags.func("log-level", "设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)", _set_level)
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    cid = require_container_id("debug", pos)
    stacks = flags.get_bool("stacks")
    ps = flags.get_bool("ps")
    log_level = log_level_box[0]
    if not stacks and not ps and log_level is None:
        raise UsageError("runsc debug: 请指定 --stacks、--ps 或 --log-level")
    debug_msg = runsc_pb2.Debug(container_id=cid, stacks=stacks, ps=ps)
    if log_level is not None:
        debug_msg.log_level = log_level
    return ParsedCommand(start=runsc_pb2.Start(debug=debug_msg))


def parse_cgroup_control(
    name: Literal["read-control", "write-control"],
    args: Sequence[str],
) -> ParsedCommand:
    expected = 5 if name == "write-control" else 4
    suffix = " <值>" if name == "write-control" else ""
    usage = f"runsc [全局选项] {name} <容器 ID> <控制器> <cgroup 路径> <文件名>{suffix}"
    flags = FlagSet(f"runsc {name}", usage)
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if len(pos) != expected or pos[0] == "":
        raise UsageError(f"runsc {name}: 需要 {expected} 个位置参数和非空容器 ID")
    ref = runsc_pb2.CgroupControlRef(
        container_id=pos[0],
        controller=pos[1],
        path=pos[2],
        name=pos[3],
    )
    if name == "read-control":
        return ParsedCommand(start=runsc_pb2.Start(read_control=ref))
    return ParsedCommand(
        start=runsc_pb2.Start(
            write_control=runsc_pb2.CgroupControlWrite(file=ref, value=pos[4])
        )
    )


def parse_list(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet("runsc list", "runsc [全局选项] list [--quiet] [--format text|json]")
    flags.bool("quiet", False, "只输出容器 ID，每行一个")
    flags.string("format", "text", "输出格式: text 或 json")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if pos:
        raise UsageError(f"runsc list: 不接受位置参数，收到 [{' '.join(pos)}]")
    raw = flags.get_string("format")
    if raw == "text":
        fmt = runsc_pb2.ListContainers.TEXT
    elif raw == "json":
        fmt = runsc_pb2.ListContainers.JSON
    else:
        raise UsageError(f'runsc list: 不支持的格式 "{raw}"')
    if flags.get_bool("quiet"):
        fmt = runsc_pb2.ListContainers.IDS
    return ParsedCommand(
        start=runsc_pb2.Start(list_containers=runsc_pb2.ListContainers(format=fmt))
    )


ControlCommand = Literal[
    "start", "state", "delete", "pause", "resume", "wait", "metric-metadata"
]


def parse_control(name: ControlCommand, args: Sequence[str]) -> ParsedCommand:
    usage = f"runsc [全局选项] {name} <容器 ID>"
    if name == "start":
        usage += "\n启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃，容器由 delete 删除。"
    flags = FlagSet(f"runsc {name}", usage)
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    ref = runsc_pb2.ContainerRef(container_id=require_container_id(name, pos))
    if name == "start":
        return ParsedCommand(start=runsc_pb2.Start(start_container=ref))
    if name == "state":
        return ParsedCommand(start=runsc_pb2.Start(state=ref))
    if name == "delete":
        return ParsedCommand(start=runsc_pb2.Start(delete=ref))
    if name == "pause":
        return ParsedCommand(start=runsc_pb2.Start(pause=ref))
    if name == "resume":
        return ParsedCommand(start=runsc_pb2.Start(resume=ref))
    if name == "wait":
        return ParsedCommand(start=runsc_pb2.Start(wait=ref))
    return ParsedCommand(start=runsc_pb2.Start(metric_metadata=ref))
