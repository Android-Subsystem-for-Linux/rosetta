"""Click commands for runsc spec, do, sandboxexec, and statefile."""

from __future__ import annotations

import json
import posixpath
import secrets
from collections.abc import Sequence

import click

from asl.devtools import edge_pb2

from ..click_go import GoBoolFlag, GoFlagCommand
from ..io_util import DevToolsError, UsageError, message_of
from ..spec import (
    JsonDict,
    apply_sandbox_options,
    build_base_oci_spec,
    merge_network_annotation,
    merge_network_bind_annotation,
    read_sandbox_options_file,
    write_spec_file,
)
from ..statefile import inspect_statefile
from .runsc_types import ParseContext, ParsedCommand


def _validate_process_paths(cmd: str, rootfs: str, cwd: str, argv: Sequence[str]) -> None:
    if not posixpath.isabs(rootfs) or not posixpath.isabs(cwd):
        raise UsageError(f'{cmd}: rootfs 和 cwd 必须是绝对路径，rootfs="{rootfs}" cwd="{cwd}"')
    if not argv or argv[0] == "":
        raise UsageError(f"{cmd}: 缺少程序名")


def _build_run_from_spec(
    name: str,
    spec: JsonDict,
    network: str,
    network_bind: str,
    detach: bool,
) -> ParsedCommand:
    if network != "" or network_bind != "":
        existing = spec.get("annotations")
        ann: dict[str, str] = dict(existing) if isinstance(existing, dict) else {}
        ann = merge_network_annotation(ann, network)
        ann = merge_network_bind_annotation(ann, network_bind)
        spec["annotations"] = ann
    cid = f"{name}-{secrets.token_hex(8)}"
    start = edge_pb2.Start(
        run=edge_pb2.Run(
            container=edge_pb2.ContainerConfig(
                container_id=cid,
                spec_json=json.dumps(spec, separators=(",", ":"), ensure_ascii=False),
            ),
            detach=detach,
        )
    )
    return ParsedCommand(start=start, retained_id=cid if detach else None)


@click.command(
    name="spec",
    cls=GoFlagCommand,
    help="在宿主机现有 bundle 目录生成 config.json（不覆盖已有文件）。",
)
@click.option(
    "--bundle", default=".", show_default=True, help="宿主机上写入 config.json 的现有目录"
)
@click.option("--rootfs", default="", help="Android 上已准备好的 rootfs 绝对路径（必填）")
@click.option("--cwd", default="/", show_default=True, help="guest 进程的绝对工作目录")
@click.argument("command", nargs=-1, type=click.UNPROCESSED)
def spec_cmd(bundle: str, rootfs: str, cwd: str, command: tuple[str, ...]) -> ParsedCommand:
    argv = ["sh"] if not command else list(command)
    _validate_process_paths("runsc spec", rootfs, cwd, argv)
    spec = build_base_oci_spec(rootfs, cwd, argv)
    return ParsedCommand(local=lambda: write_spec_file(bundle, spec))


@click.command(
    name="do",
    cls=GoFlagCommand,
    help="使用默认配置前台执行临时容器，退出后自动清理。",
)
@click.option("--root", "rootfs", default="", help="Android 上已准备好的 rootfs 绝对路径（必填）")
@click.option("--cwd", default="/", show_default=True, help="guest 进程的绝对工作目录")
@click.argument("command", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def do_cmd(ctx_obj: ParseContext, rootfs: str, cwd: str, command: tuple[str, ...]) -> ParsedCommand:
    argv = list(command)
    _validate_process_paths("runsc do", rootfs, cwd, argv)
    spec = build_base_oci_spec(rootfs, cwd, argv)
    try:
        return _build_run_from_spec("do", spec, ctx_obj.network, ctx_obj.network_bind, detach=False)
    except Exception as exc:
        raise UsageError(f"runsc do: {message_of(exc)}") from exc


@click.command(
    name="sandboxexec",
    cls=GoFlagCommand,
    help="从上游 SandboxOptions 启动分离容器并输出容器 ID。",
)
@click.option("--rootfs", default="", help="Android 上已准备好的 rootfs 绝对路径（必填）")
@click.option("--cwd", default="/", show_default=True, help="guest 进程的绝对工作目录")
@click.option(
    "--options",
    "options_path",
    default="",
    help="宿主机上的 SandboxOptions 文件，支持 textproto 或二进制 Protobuf",
)
@click.argument("command", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def sandboxexec_cmd(
    ctx_obj: ParseContext,
    rootfs: str,
    cwd: str,
    options_path: str,
    command: tuple[str, ...],
) -> ParsedCommand:
    argv = list(command)
    _validate_process_paths("runsc sandboxexec", rootfs, cwd, argv)
    if not posixpath.isabs(argv[0]):
        raise UsageError(f'runsc sandboxexec: 程序须为 guest 绝对路径，收到 "{argv[0]}"')
    if options_path == "":
        raise UsageError("runsc sandboxexec: 需要 --options")
    spec = build_base_oci_spec(rootfs, cwd, argv)
    try:
        options = read_sandbox_options_file(options_path)
        apply_sandbox_options(spec, options)
        return _build_run_from_spec(
            "sandboxexec", spec, ctx_obj.network, ctx_obj.network_bind, detach=True
        )
    except Exception as exc:
        detail = message_of(exc)
        raise UsageError(
            detail if detail.startswith("runsc sandboxexec:") else f"runsc sandboxexec: {detail}"
        ) from exc


@click.command(
    name="statefile",
    cls=GoFlagCommand,
    help="本机读取 checkpoint 镜像头元数据并校验完整性。",
)
@click.option("--list", "is_list", cls=GoBoolFlag, default=False, help="列出镜像头中的元数据键")
@click.option("--get", "get_key", default="", help="读取镜像头中的一个元数据键")
@click.option("--key", default="", help="镜像完整性校验密钥")
@click.argument("files", nargs=-1, type=click.UNPROCESSED)
def statefile_cmd(
    is_list: bool,
    get_key: str,
    key: str,
    files: tuple[str, ...],
) -> ParsedCommand:
    if len(files) != 1 or files[0] == "":
        raise UsageError(f"runsc statefile: 需要一个宿主机镜像文件，收到 [{' '.join(files)}]")
    if is_list and get_key != "":
        raise UsageError("runsc statefile: --list 与 --get 只能指定一项")
    file_path = files[0]

    def _run_local() -> None:
        try:
            inspect_statefile(file_path, key, get_key)
        except Exception as exc:
            raise DevToolsError(f'runsc statefile "{file_path}": {message_of(exc)}') from exc

    return ParsedCommand(local=_run_local)


SPEC_COMMANDS: tuple[click.Command, ...] = (
    spec_cmd,
    do_cmd,
    sandboxexec_cmd,
    statefile_cmd,
)
