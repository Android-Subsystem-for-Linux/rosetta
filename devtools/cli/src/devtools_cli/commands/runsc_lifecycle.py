"""Click commands for runsc container lifecycle, control, exec, kill, cgroup, debug, and queries."""

from __future__ import annotations

import posixpath
import re
from collections.abc import Sequence
from typing import Literal

import click
from google.protobuf import empty_pb2
from rosetta.hosted import bindings_pb2
from rosetta.runsc import runsc_pb2

from ..click_go import GoBoolFlag, GoFlagCommand
from ..io_util import UsageError, message_of
from ..spec import absolute_path, apply_network_to_bundle_json, read_bundle_config
from .runsc_types import ParseContext, ParsedCommand, require_container_id, strip_single_dashdash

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


@click.command(name="run", cls=GoFlagCommand, help="从宿主机 bundle 创建并运行容器。")
@click.option("--bundle", default=".", show_default=True, help="宿主机上包含 config.json 的 bundle 目录")
@click.option(
    "--detach",
    cls=GoBoolFlag,
    default=False,
    help="启动后立即返回并保留容器；stdin EOF，输出由 Android 丢弃",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def run_cmd(ctx_obj: ParseContext, bundle: str, detach: bool, pos: tuple[str, ...]) -> ParsedCommand:
    container = _read_bundle("run", bundle, pos, ctx_obj.network)
    return ParsedCommand(start=runsc_pb2.Start(run=runsc_pb2.Run(container=container, detach=detach)))


@click.command(name="create", cls=GoFlagCommand, help="创建容器但不执行 init。")
@click.option("--bundle", default=".", show_default=True, help="宿主机上包含 config.json 的 bundle 目录")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def create_cmd(ctx_obj: ParseContext, bundle: str, pos: tuple[str, ...]) -> ParsedCommand:
    container = _read_bundle("create", bundle, pos, ctx_obj.network)
    return ParsedCommand(start=runsc_pb2.Start(create=container))


@click.command(name="checkpoint", cls=GoFlagCommand, help="保存容器 checkpoint 镜像到 Android 目录。")
@click.option("--image-path", default="", help="Android 上保存 checkpoint 镜像的绝对路径目录")
@click.option(
    "--leave-running",
    cls=GoBoolFlag,
    default=False,
    help="保存后容器继续运行；缺省时容器随后退出",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def checkpoint_cmd(image_path: str, leave_running: bool, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("checkpoint", pos)
    if image_path == "":
        raise UsageError("runsc checkpoint: 缺 --image-path")
    return ParsedCommand(
        start=runsc_pb2.Start(
            checkpoint=runsc_pb2.Checkpoint(
                container_id=cid,
                image_path=image_path,
                leave_running=leave_running,
            )
        )
    )


@click.command(name="restore", cls=GoFlagCommand, help="从 checkpoint 镜像恢复容器。")
@click.option("--bundle", default=".", show_default=True, help="宿主机上包含 config.json 的 bundle 目录")
@click.option("--image-path", default="", help="Android 上保存 checkpoint 镜像的绝对路径目录")
@click.option(
    "--detach",
    cls=GoBoolFlag,
    default=False,
    help="恢复后立即返回并保留容器；stdin EOF，输出由 Android 丢弃",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def restore_cmd(
    ctx_obj: ParseContext,
    bundle: str,
    image_path: str,
    detach: bool,
    pos: tuple[str, ...],
) -> ParsedCommand:
    if image_path == "":
        raise UsageError("runsc restore: 缺 --image-path")
    container = _read_bundle("restore", bundle, pos, ctx_obj.network)
    return ParsedCommand(
        start=runsc_pb2.Start(
            restore=runsc_pb2.Restore(
                container=container,
                image_path=image_path,
                detach=detach,
            )
        )
    )


@click.command(name="exec", cls=GoFlagCommand, help="在运行中的容器内启动新进程。")
@click.option("--cwd", default="", help="覆盖 guest 工作目录（绝对路径）")
@click.option("--env", "envs", multiple=True, help="添加或覆盖环境变量 名称=值，可重复指定")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def exec_cmd(cwd: str, envs: tuple[str, ...], pos: tuple[str, ...]) -> ParsedCommand:
    if cwd != "" and not posixpath.isabs(cwd):
        raise UsageError(f'runsc exec: guest 工作目录 "{cwd}" 不是绝对路径')
    for entry in envs:
        if entry.find("=") <= 0:
            raise UsageError("runsc exec: 环境变量应为名称=值")
    if not pos or pos[0] == "":
        raise UsageError(f"runsc exec: 缺容器 ID，收到 [{' '.join(pos)}]")
    cid = pos[0]
    argv = strip_single_dashdash(pos[1:])
    if not argv:
        raise UsageError(f'runsc exec: 容器 "{cid}" 缺命令')
    return ParsedCommand(
        start=runsc_pb2.Start(
            exec=runsc_pb2.Exec(
                container_id=cid,
                request=bindings_pb2.ExecRequest(
                    overrides=bindings_pb2.ExecOverrides(
                        argv=argv,
                        cwd=cwd,
                        env=list(envs),
                    )
                ),
            )
        )
    )


@click.command(name="kill", cls=GoFlagCommand, help="向容器 init 或全部进程发送 Linux ABI 信号。")
@click.option("--all", "all_procs", cls=GoBoolFlag, default=False, help="向容器内全部进程发送信号")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def kill_cmd(all_procs: bool, pos: tuple[str, ...]) -> ParsedCommand:
    if len(pos) == 0 or len(pos) > 2 or pos[0] == "":
        raise UsageError(f"runsc kill: 需要容器 ID 和可选信号，收到 [{' '.join(pos)}]")
    sig_num = _parse_linux_signal(pos[1]) if len(pos) == 2 else 15
    return ParsedCommand(
        start=runsc_pb2.Start(
            kill=runsc_pb2.Kill(container_id=pos[0], all=all_procs, signal=sig_num)
        )
    )


@click.command(name="ps", cls=GoFlagCommand, help="列出容器内 guest 进程。")
@click.option("--format", "fmt_raw", default="table", show_default=True, help="输出格式: table 或 json")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def ps_cmd(fmt_raw: str, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("ps", pos)
    if fmt_raw == "table":
        fmt = runsc_pb2.Ps.TABLE
    elif fmt_raw == "json":
        fmt = runsc_pb2.Ps.JSON
    else:
        raise UsageError(f'runsc ps: 不支持的格式 "{fmt_raw}"')
    return ParsedCommand(start=runsc_pb2.Start(ps=runsc_pb2.Ps(container_id=cid, format=fmt)))


@click.command(name="usage", cls=GoFlagCommand, help="输出容器内存用量 JSON。")
@click.option("--full", cls=GoBoolFlag, default=False, help="按类别采集详细的内存用量")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def usage_cmd(full: bool, pos: tuple[str, ...]) -> ParsedCommand:
    return ParsedCommand(
        start=runsc_pb2.Start(
            memory_usage=runsc_pb2.MemoryUsageRequest(
                container_id=require_container_id("usage", pos),
                full=full,
            )
        )
    )


@click.command(name="events", cls=GoFlagCommand, help="采样并输出容器统计 JSON。")
@click.option("--stats", cls=GoBoolFlag, default=False, help="采集一次统计后退出")
@click.option("--interval", type=int, default=5, show_default=True, help="持续输出时的采集间隔（秒）")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def events_cmd(stats: bool, interval: int, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("events", pos)
    if interval <= 0 or interval > _INT32_MAX:
        raise UsageError(f"runsc events: 非法采集间隔 {interval} 秒")
    return ParsedCommand(
        start=runsc_pb2.Start(
            events=runsc_pb2.Events(container_id=cid, stats=stats, interval_seconds=interval)
        )
    )


@click.command(name="features", cls=GoFlagCommand, help="输出 Android 运行时的 OCI 能力 JSON。")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def features_cmd(pos: tuple[str, ...]) -> ParsedCommand:
    if pos:
        raise UsageError(f"runsc features: 不接受位置参数，收到 [{' '.join(pos)}]")
    return ParsedCommand(start=runsc_pb2.Start(features=empty_pb2.Empty()))


@click.command(name="cpu-features", cls=GoFlagCommand, help="查询目标容器 Sentry 看到的宿主 CPU 特征。")
@click.option("--bitmask", cls=GoBoolFlag, default=False, help="输出逗号分隔的十六进制 uint32 位图")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def cpu_features_cmd(bitmask: bool, pos: tuple[str, ...]) -> ParsedCommand:
    return ParsedCommand(
        start=runsc_pb2.Start(
            cpu_features=runsc_pb2.CpuFeaturesRequest(
                container_id=require_container_id("cpu-features", pos),
                bitmask=bitmask,
            )
        )
    )


@click.command(name="update", cls=GoFlagCommand, help="更新容器 guest cgroup 限制。")
@click.option("--pids-limit", type=int, default=0, help="guest cgroup v2 子组的进程与线程总数上限（正整数）")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def update_cmd(pids_limit: int, pos: tuple[str, ...]) -> ParsedCommand:
    cid = require_container_id("update", pos)
    if pids_limit <= 0:
        raise UsageError(f"runsc update: --pids-limit 须为正整数，收到 {pids_limit}")
    return ParsedCommand(
        start=runsc_pb2.Start(
            update_pids_limit=runsc_pb2.UpdatePidsLimit(container_id=cid, limit=pids_limit)
        )
    )


@click.command(name="read", cls=GoFlagCommand, help="读取运行或暂停容器内文件字节流。")
@click.option("--offset", type=int, default=0, show_default=True, help="从文件的此字节偏移开始")
@click.option("--size", type=int, default=0, show_default=True, help="最多读取的字节数，0 表示读到 EOF")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def read_cmd(offset: int, size: int, pos: tuple[str, ...]) -> ParsedCommand:
    if len(pos) != 2 or pos[0] == "" or not posixpath.isabs(pos[1]):
        raise UsageError(f"runsc read: 需要容器 ID 和 guest 绝对路径，收到 [{' '.join(pos)}]")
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


@click.command(name="debug", cls=GoFlagCommand, help="调整 Sentry 日志级别或导出 Go 栈/进程表。")
@click.option("--stacks", cls=GoBoolFlag, default=False, help="输出 Sentry 的 Go goroutine 栈")
@click.option("--ps", cls=GoBoolFlag, default=False, help="输出 guest 进程表")
@click.option(
    "--log-level",
    default=None,
    help="设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def debug_cmd(
    stacks: bool,
    ps: bool,
    log_level: str | None,
    pos: tuple[str, ...],
) -> ParsedCommand:
    parsed_level: int | None = None
    if log_level is not None:
        low = log_level.lower()
        if low in ("warning", "0"):
            parsed_level = 0
        elif low in ("info", "1"):
            parsed_level = 1
        elif low in ("debug", "2"):
            parsed_level = 2
        else:
            raise UsageError(f'runsc debug: 不支持的日志级别 "{log_level}"')
    cid = require_container_id("debug", pos)
    if not stacks and not ps and parsed_level is None:
        raise UsageError("runsc debug: 请指定 --stacks、--ps 或 --log-level")
    debug_msg = runsc_pb2.Debug(container_id=cid, stacks=stacks, ps=ps)
    if parsed_level is not None:
        debug_msg.log_level = parsed_level
    return ParsedCommand(start=runsc_pb2.Start(debug=debug_msg))


def _make_cgroup_cmd(name: Literal["read-control", "write-control"]) -> click.Command:
    expected = 5 if name == "write-control" else 4
    help_text = "写入容器 guest cgroup 控制文件。" if name == "write-control" else "读取容器 guest cgroup 控制文件。"

    @click.command(name=name, cls=GoFlagCommand, help=help_text)
    @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
    def _cmd(pos: tuple[str, ...]) -> ParsedCommand:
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

    return _cmd


@click.command(name="list", cls=GoFlagCommand, help="列出 Android 设备上的容器。")
@click.option("--quiet", cls=GoBoolFlag, default=False, help="只输出容器 ID，每行一个")
@click.option("--format", "fmt_raw", default="text", show_default=True, help="输出格式: text 或 json")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def list_cmd(quiet: bool, fmt_raw: str, pos: tuple[str, ...]) -> ParsedCommand:
    if pos:
        raise UsageError(f"runsc list: 不接受位置参数，收到 [{' '.join(pos)}]")
    if fmt_raw == "text":
        fmt = runsc_pb2.ListContainers.TEXT
    elif fmt_raw == "json":
        fmt = runsc_pb2.ListContainers.JSON
    else:
        raise UsageError(f'runsc list: 不支持的格式 "{fmt_raw}"')
    if quiet:
        fmt = runsc_pb2.ListContainers.IDS
    return ParsedCommand(
        start=runsc_pb2.Start(list_containers=runsc_pb2.ListContainers(format=fmt))
    )


ControlCommand = Literal[
    "start", "state", "delete", "pause", "resume", "wait", "metric-metadata"
]


def _make_control_cmd(name: ControlCommand) -> click.Command:
    help_map: dict[ControlCommand, str] = {
        "start": "启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃。",
        "state": "查询单个容器的 JSON 状态。",
        "delete": "删除已停止的容器。",
        "pause": "暂停运行中的容器。",
        "resume": "恢复已暂停的容器。",
        "wait": "等待容器 init 退出并输出退出码 JSON。",
        "metric-metadata": "查询容器 Prometheus 指标元数据。",
    }

    @click.command(name=name, cls=GoFlagCommand, help=help_map[name])
    @click.argument("pos", nargs=-1, type=click.UNPROCESSED)
    def _cmd(pos: tuple[str, ...]) -> ParsedCommand:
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

    return _cmd


LIFECYCLE_COMMANDS: tuple[click.Command, ...] = (
    run_cmd,
    create_cmd,
    checkpoint_cmd,
    restore_cmd,
    exec_cmd,
    kill_cmd,
    ps_cmd,
    usage_cmd,
    events_cmd,
    features_cmd,
    cpu_features_cmd,
    update_cmd,
    read_cmd,
    debug_cmd,
    _make_cgroup_cmd("read-control"),
    _make_cgroup_cmd("write-control"),
    list_cmd,
    _make_control_cmd("start"),
    _make_control_cmd("state"),
    _make_control_cmd("delete"),
    _make_control_cmd("pause"),
    _make_control_cmd("resume"),
    _make_control_cmd("wait"),
    _make_control_cmd("metric-metadata"),
)
