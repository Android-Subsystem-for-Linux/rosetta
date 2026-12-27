"""Shared Click parameter types and command registration helper for asl_device CLI."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from typing import Any

import click

from .cli_types import DurationSeconds, EnvPair
from .core.context import DeviceContext

DURATION = DurationSeconds()
ENV_PAIR = EnvPair()
POS_INT = click.IntRange(min=1)
NONNEG_INT = click.IntRange(min=0)


def _bazel_config_option() -> click.Option:
    return click.Option(
        ["--bazel-config"],
        default=None,
        help="Bazel --config profile for inner builds (e.g. local, rbe).",
    )


def _common_params(*, require_serial: bool = False) -> list[click.Parameter]:
    return [
        click.Option(
            ["--serial"],
            default=None if require_serial else "",
            required=require_serial,
            envvar="ANDROID_SERIAL",
            help="ADB device serial (default $ANDROID_SERIAL).",
        ),
        click.Option(
            ["--report"],
            default="",
            help="Report directory (default tests/build/reports/COMMAND-TIME).",
        ),
        click.Option(["--mask"], default="", help="Hexadecimal CPU affinity mask for taskset."),
        _bazel_config_option(),
    ]


def register_command(
    group: click.Group,
    name: str,
    help_text: str,
    handler: Callable[..., None],
    params: Sequence[click.Parameter] = (),
    *,
    common: bool = True,
    bazel_config_only: bool = False,
    create_report_dir: bool = True,
    require_serial: bool = False,
) -> None:
    def _callback(**kwargs: Any) -> None:
        raw_serial = kwargs.pop("serial", None)
        serial = "" if raw_serial is None else str(raw_serial)
        if require_serial and not serial.strip():
            raise click.UsageError(f"{name} requires --serial (or $ANDROID_SERIAL)")
        report = str(kwargs.pop("report", ""))
        mask = str(kwargs.pop("mask", ""))
        bazel_config: str | None = kwargs.pop("bazel_config", None)
        ctx = DeviceContext.create(
            name,
            serial=serial,
            report=report,
            mask=mask,
            bazel_config=bazel_config,
            create_report_dir=create_report_dir,
        )
        handler(ctx, **kwargs)

    all_params: list[click.Parameter] = []
    if common:
        all_params.extend(_common_params(require_serial=require_serial))
    elif bazel_config_only:
        all_params.append(_bazel_config_option())
    all_params.extend(params)
    group.add_command(
        click.Command(name=name, help=help_text, params=all_params, callback=_callback)
    )


def opt(*decls: str, **kwargs: Any) -> click.Option:
    return click.Option(list(decls), **kwargs)


def arg(name: str, **kwargs: Any) -> click.Argument:
    return click.Argument([name], **kwargs)
