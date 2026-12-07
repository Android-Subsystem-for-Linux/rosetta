"""runsc spec, do, sandboxexec, and statefile subcommands."""

from __future__ import annotations

import json
import posixpath
import secrets
from collections.abc import Sequence

from rosetta.runsc import runsc_pb2

from ..flags import FlagSet
from ..io_util import DevToolsError, UsageError, message_of
from ..spec import (
    JsonDict,
    apply_sandbox_options,
    build_base_oci_spec,
    merge_network_annotation,
    read_sandbox_options_file,
    write_spec_file,
)
from ..statefile import inspect_statefile
from .runsc_types import ParseContext, ParsedCommand, help_aware


def _validate_process_paths(cmd: str, rootfs: str, cwd: str, argv: Sequence[str]) -> None:
    if not posixpath.isabs(rootfs) or not posixpath.isabs(cwd):
        raise UsageError(f'{cmd}: rootfs 和 cwd 必须是绝对路径，rootfs="{rootfs}" cwd="{cwd}"')
    if not argv or argv[0] == "":
        raise UsageError(f"{cmd}: 缺少程序名")


def _build_run_from_spec(name: str, spec: JsonDict, network: str, detach: bool) -> ParsedCommand:
    if network != "":
        existing = spec.get("annotations")
        ann: dict[str, str] = dict(existing) if isinstance(existing, dict) else {}
        spec["annotations"] = merge_network_annotation(ann, network)
    cid = f"{name}-{secrets.token_hex(8)}"
    start = runsc_pb2.Start(
        run=runsc_pb2.Run(
            container=runsc_pb2.ContainerConfig(
                container_id=cid,
                spec_json=json.dumps(spec, separators=(",", ":"), ensure_ascii=False),
            ),
            detach=detach,
        )
    )
    return ParsedCommand(start=start, retained_id=cid if detach else "")


def parse_spec(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc spec",
        "runsc [全局选项] spec [--bundle <目录>] --rootfs <Android 绝对路径> "
        "[--cwd <guest 目录>] [-- 程序 参数...]",
    )
    flags.string("bundle", ".", "Mac 上写入 config.json 的现有`目录`；不覆盖已有文件")
    flags.string("rootfs", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）")
    flags.string("cwd", "/", "guest 进程的绝对工作`目录`")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    rootfs = flags.get_string("rootfs")
    cwd = flags.get_string("cwd")
    argv = ["sh"] if not pos else pos
    _validate_process_paths("runsc spec", rootfs, cwd, argv)
    spec = build_base_oci_spec(rootfs, cwd, argv)
    bundle = flags.get_string("bundle")
    return ParsedCommand(local=lambda: write_spec_file(bundle, spec))


def parse_do(args: Sequence[str], ctx: ParseContext) -> ParsedCommand:
    flags = FlagSet(
        "runsc do",
        "runsc [全局选项] do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]",
    )
    flags.string("root", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）")
    flags.string("cwd", "/", "guest 进程的绝对工作`目录`")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    root = flags.get_string("root")
    cwd = flags.get_string("cwd")
    _validate_process_paths("runsc do", root, cwd, pos)
    spec = build_base_oci_spec(root, cwd, pos)
    try:
        return _build_run_from_spec("do", spec, ctx.network, detach=False)
    except Exception as exc:
        raise UsageError(f"runsc do: {message_of(exc)}") from exc


def parse_sandbox_exec(args: Sequence[str], ctx: ParseContext) -> ParsedCommand:
    flags = FlagSet(
        "runsc sandboxexec",
        "runsc sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> "
        "[--cwd <guest 目录>] [--] <程序> [参数...]",
    )
    flags.string("rootfs", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）")
    flags.string("cwd", "/", "guest 进程的绝对工作`目录`")
    flags.string("options", "", "Mac 上的 SandboxOptions `文件`，支持 textproto 或二进制 Protobuf")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    rootfs = flags.get_string("rootfs")
    cwd = flags.get_string("cwd")
    _validate_process_paths("runsc sandboxexec", rootfs, cwd, pos)
    if not posixpath.isabs(pos[0]):
        raise UsageError(f'runsc sandboxexec: 程序须为 guest 绝对路径，收到 "{pos[0]}"')
    options_path = flags.get_string("options")
    if options_path == "":
        raise UsageError("runsc sandboxexec: 需要 --options")
    spec = build_base_oci_spec(rootfs, cwd, pos)
    try:
        options = read_sandbox_options_file(options_path)
        apply_sandbox_options(spec, options)
        return _build_run_from_spec("sandboxexec", spec, ctx.network, detach=True)
    except Exception as exc:
        detail = message_of(exc)
        raise UsageError(
            detail if detail.startswith("runsc sandboxexec:") else f"runsc sandboxexec: {detail}"
        ) from exc


def parse_statefile(args: Sequence[str]) -> ParsedCommand:
    flags = FlagSet(
        "runsc statefile",
        "runsc statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>",
    )
    flags.bool("list", False, "列出镜像头中的元数据键（默认行为）")
    flags.string("get", "", "读取镜像头中的一个元数据`键`")
    flags.string("key", "", "镜像完整性校验`密钥`")
    pos = help_aware(flags, lambda: flags.parse(args))
    if pos is None:
        return ParsedCommand(local=lambda: None)
    if len(pos) != 1 or pos[0] == "":
        raise UsageError(f"runsc statefile: 需要一个 Mac 镜像文件，收到 [{' '.join(pos)}]")
    is_list = flags.get_bool("list")
    get_key = flags.get_string("get")
    if is_list and get_key != "":
        raise UsageError("runsc statefile: --list 与 --get 只能指定一项")
    file_path = pos[0]
    key = flags.get_string("key")

    def _run_local() -> None:
        try:
            inspect_statefile(file_path, key, get_key)
        except Exception as exc:
            raise DevToolsError(f'runsc statefile "{file_path}": {message_of(exc)}') from exc

    return ParsedCommand(local=_run_local)
