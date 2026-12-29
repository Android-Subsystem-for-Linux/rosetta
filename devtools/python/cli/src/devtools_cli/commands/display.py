"""Click `devtools display` command group controlling Android full-screen container display."""

from __future__ import annotations

from dataclasses import dataclass

import click
from google.protobuf import empty_pb2

from asl.devtools import edge_pb2
from devtools_common.adb_async import AsyncAdbDevice
from devtools_common.platform import CancelToken

from ..adb import ROSETTA_APP_TARGET
from ..click_go import GoFlagCommand, GoFlagGroup
from ..io_util import UsageError, err_bytes, out_bytes
from ..session import EdgeSession, EdgeSessionOptions


@dataclass(frozen=True)
class DisplayCommandSpec:
    close: bool
    container_id: str = ""
    container_name: str = ""


@click.group(
    name="display",
    cls=GoFlagGroup,
    invoke_without_command=True,
    help="通过 DevToolsEdge 控制 Android 侧容器全屏显示路由。",
)
@click.pass_context
def display_group(ctx: click.Context) -> None:
    if ctx.invoked_subcommand is None:
        raise UsageError(
            "devtools display: 缺子命令（支持 open / close）；使用 devtools display --help 查看用法"
        )


@click.command(
    name="open",
    cls=GoFlagCommand,
    context_settings={"allow_interspersed_args": True},
    help="将 MainShellActivity 拉至前台并打开指定容器的全屏显示。",
)
@click.option("--name", default="", help="可选的显示标题名称")
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def _open_cmd(name: str, pos: tuple[str, ...]) -> DisplayCommandSpec:
    if len(pos) != 1 or not pos[0].strip():
        raise UsageError(f"devtools display open: 需要一个容器 ID，收到 [{' '.join(pos)}]")
    return DisplayCommandSpec(
        close=False,
        container_id=pos[0].strip(),
        container_name=name.strip(),
    )


@click.command(
    name="close",
    cls=GoFlagCommand,
    help="关闭当前活动容器的全屏显示并返回仪表盘。",
)
@click.argument("pos", nargs=-1, type=click.UNPROCESSED)
def _close_cmd(pos: tuple[str, ...]) -> DisplayCommandSpec:
    if pos:
        raise UsageError(f"devtools display close: 不接受位置参数，收到 [{' '.join(pos)}]")
    return DisplayCommandSpec(close=True)


display_group.add_command(_open_cmd)
display_group.add_command(_close_cmd)


async def run_display_spec(spec: DisplayCommandSpec, serial: str, cancel: CancelToken) -> int:
    if spec.close:
        display = edge_pb2.Display(close=empty_pb2.Empty())
    else:
        device = AsyncAdbDevice(serial, target=ROSETTA_APP_TARGET)
        await device.start_main_activity(cancel)
        display = edge_pb2.Display(
            open=edge_pb2.DisplayOpen(
                container_id=spec.container_id,
                container_name=spec.container_name,
            )
        )
    session = EdgeSession(
        EdgeSessionOptions(
            start=edge_pb2.Start(display=display),
            serial=serial,
            input_source=None,
            write_stdout=out_bytes,
            write_stderr=err_bytes,
        )
    )
    return await session.run(cancel)
