"""Entry point for `python -m devtools_cli` inside Cosmopolitan Python Fat APE."""

from __future__ import annotations

import os

# Must be set before importing google.protobuf so pure-Python implementation is always selected.
os.environ["PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION"] = "python"

import signal
import sys
import traceback
from types import FrameType

from .cli import parse_root_args
from .commands.docker import run_docker
from .commands.runsc import run_runsc
from .io_util import DevToolsError, UsageError, err_line, message_of
from .platform_util import CancelToken


def main(argv: list[str] | None = None) -> int:
    if hasattr(signal, "SIGPIPE"):
        signal.signal(signal.SIGPIPE, signal.SIG_IGN)

    cancel = CancelToken()

    def _on_signal(signum: int, _frame: FrameType | None) -> None:
        cancel.cancel(f"interrupted ({signum})")

    prev_int = signal.signal(signal.SIGINT, _on_signal)
    prev_term = (
        signal.signal(signal.SIGTERM, _on_signal) if hasattr(signal, "SIGTERM") else None
    )

    try:
        args = sys.argv[1:] if argv is None else argv
        parsed = parse_root_args(args)
        if parsed.help:
            return 0
        if parsed.command == "runsc":
            return run_runsc(parsed.args, parsed.device, cancel)
        return run_docker(parsed.args, parsed.device, cancel)
    except UsageError as exc:
        err_line(message_of(exc))
        return 2
    except DevToolsError as exc:
        err_line(message_of(exc))
        return 1
    except KeyboardInterrupt:
        return 1
    except Exception as exc:
        err_line(message_of(exc))
        err_line(traceback.format_exc().rstrip("\n"))
        return 1
    finally:
        cancel.cancel("shutdown")
        signal.signal(signal.SIGINT, prev_int)
        if prev_term is not None and hasattr(signal, "SIGTERM"):
            signal.signal(signal.SIGTERM, prev_term)


if __name__ == "__main__":
    raise SystemExit(main())
