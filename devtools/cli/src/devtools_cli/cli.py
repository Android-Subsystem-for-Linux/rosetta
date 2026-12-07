"""Root CLI argument parser: devtools [--device <serial>] <runsc|docker> ..."""

from __future__ import annotations

import os
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Literal

from .flags import FlagSet, HelpSignal
from .io_util import UsageError, out

_ROOT_USAGE = """devtools [--device <序列号>] <命令> [选项] [参数]

命令:
  runsc   在设备上运行容器
  docker  把设备的 Docker Engine 转发到本机

全局选项必须放在命令前。--device 缺省取 ANDROID_SERIAL，都没有时由 adb 选择唯一设备。
使用 devtools <命令> --help 查看命令帮助。"""

RootCommand = Literal["runsc", "docker", ""]


@dataclass(frozen=True)
class RootDispatch:
    help: bool
    device: str
    command: RootCommand
    args: list[str]


def parse_root_args(
    argv: Sequence[str],
    default_device: str | None = None,
) -> RootDispatch:
    device = os.environ.get("ANDROID_SERIAL", "") if default_device is None else default_device
    flags = FlagSet("devtools", _ROOT_USAGE)

    def _set_device(value: str) -> None:
        nonlocal device
        if value == "":
            raise ValueError("设备序列号不能为空")
        device = value

    flags.func("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择", _set_device)

    try:
        rest = flags.parse(argv)
    except HelpSignal:
        out(flags.usage_text())
        return RootDispatch(help=True, device=device, command="", args=[])

    if not rest:
        raise UsageError("devtools: 缺命令；使用 devtools --help 查看用法")
    command = rest[0]
    if command == "runsc":
        return RootDispatch(help=False, device=device, command="runsc", args=rest[1:])
    if command == "docker":
        return RootDispatch(help=False, device=device, command="docker", args=rest[1:])
    raise UsageError(f'devtools: 未知命令 "{command}"')
