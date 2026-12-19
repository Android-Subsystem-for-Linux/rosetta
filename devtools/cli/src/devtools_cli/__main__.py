"""Executable entry point for the Cosmopolitan Python Fat APE (`python -I -m devtools_cli`)."""

from __future__ import annotations

import asyncio
import os
import signal
import sys

# Must be configured before importing protobuf, grpclib, or multidict so pure-Python backends are used.
os.environ.setdefault("PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION", "python")
os.environ.setdefault("MULTIDICT_NO_EXTENSIONS", "1")

if hasattr(signal, "SIGPIPE"):
    signal.signal(signal.SIGPIPE, signal.SIG_IGN)

from devtools_common.platform import (  # noqa: E402
    CancelToken,
    install_cancel_signals,
    run_poll,
)

from .cli import run_cli_main  # noqa: E402
from .io_util import DevToolsError, UsageError, err_line, message_of  # noqa: E402


async def _run(argv: list[str]) -> int:
    cancel = CancelToken()
    restore_signals = install_cancel_signals(asyncio.get_running_loop(), cancel)
    try:
        return await run_cli_main(argv, cancel)
    finally:
        restore_signals()


def main() -> int:
    try:
        return run_poll(_run(sys.argv[1:]))
    except UsageError as exc:
        err_line(message_of(exc))
        return 2
    except DevToolsError as exc:
        err_line(message_of(exc))
        return 1
    except KeyboardInterrupt:
        return 130
    except Exception as exc:
        err_line(message_of(exc))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
