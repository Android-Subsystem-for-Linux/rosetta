"""CLI entry point for `python -m asl_device`."""

from __future__ import annotations

import sys

import click

from .cli import cli
from .core.context import ExitCodeError


def main(argv: list[str] | None = None) -> int:
    try:
        cli.main(args=argv, prog_name="device", standalone_mode=False)
    except ExitCodeError as exc:
        return exc.code
    except click.ClickException as exc:
        exc.show()
        return exc.exit_code
    except click.Abort:
        return 1
    except SystemExit as exc:
        code = exc.code
        return code if isinstance(code, int) else 1
    except Exception as exc:
        print(f"device: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
