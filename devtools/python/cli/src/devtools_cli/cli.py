"""Top-level Click `devtools` group dispatching `--device`, `docker`, `runsc`, `display`, and `help`."""

from __future__ import annotations

from collections.abc import Sequence

import click

from devtools_common.platform import CancelToken

from .click_go import GoFlagCommand, GoFlagGroup, emit_help, invoke_click
from .commands.display import DisplayCommandSpec, display_group, run_display_spec
from .commands.docker import DockerCommandSpec, docker_cmd, run_docker_spec
from .commands.runsc import execute_runsc_parsed, runsc_group
from .commands.runsc_types import ParseContext, ParsedCommand
from .io_util import UsageError


@click.group(
    name="devtools",
    cls=GoFlagGroup,
    invoke_without_command=True,
    help="ASL 宿主机命令行工具：提供 devtools docker 隧道、devtools runsc 容器管理与 devtools display 显示控制。",
)
@click.option(
    "--device",
    default=None,
    envvar="ANDROID_SERIAL",
    help="Android 设备序列号（覆盖 ANDROID_SERIAL）",
)
@click.pass_context
def devtools_group(ctx: click.Context, device: str | None) -> None:
    if device is not None and device == "":
        source = ctx.get_parameter_source("device")
        if source == click.core.ParameterSource.COMMANDLINE:
            raise UsageError("devtools: --device 不能为空")
    resolved = device or ""
    if isinstance(ctx.obj, ParseContext):
        ctx.obj.serial = resolved
    else:
        ctx.obj = ParseContext(serial=resolved)
    if ctx.invoked_subcommand is None:
        raise UsageError("devtools: 缺子命令；使用 devtools --help 查看用法")


@click.command(name="help", cls=GoFlagCommand, help="显示 devtools 帮助信息。")
def _help_cmd() -> ParsedCommand:
    return ParsedCommand(local=lambda: emit_help(devtools_group, "devtools"))


devtools_group.add_command(docker_cmd)
devtools_group.add_command(runsc_group)
devtools_group.add_command(display_group)
devtools_group.add_command(_help_cmd)


def parse_devtools_args(
    args: Sequence[str],
) -> tuple[str, ParsedCommand | DockerCommandSpec | DisplayCommandSpec | None]:
    """Parse full `devtools` argv through the 3-level Click tree without executing I/O."""
    ctx_obj = ParseContext()
    result = invoke_click(devtools_group, "devtools", args, obj=ctx_obj)
    if result is None:
        return ctx_obj.serial, None
    if isinstance(result, (ParsedCommand, DockerCommandSpec, DisplayCommandSpec)):
        return ctx_obj.serial, result
    raise UsageError("devtools: 内部解析异常")


async def run_cli_main(args: Sequence[str], cancel: CancelToken) -> int:
    serial, parsed = parse_devtools_args(args)
    if parsed is None:
        return 0
    if isinstance(parsed, DockerCommandSpec):
        return await run_docker_spec(parsed, serial, cancel)
    if isinstance(parsed, DisplayCommandSpec):
        return await run_display_spec(parsed, serial, cancel)
    return await execute_runsc_parsed(parsed, serial, cancel)
