"""Executable entry point for the Cosmopolitan Python Fat APE (`python -I -m devtools_cli`)."""

from __future__ import annotations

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
    new_poll_event_loop,
)

from .cli import run_cli_main  # noqa: E402
from .io_util import DevToolsError, UsageError, err_line, message_of  # noqa: E402


def main() -> int:
    loop = new_poll_event_loop()
    try:
        import asyncio

        asyncio.set_event_loop(loop)
        cancel = CancelToken()
        restore_signals = install_cancel_signals(loop, cancel)
        try:
            return loop.run_until_complete(run_cli_main(sys.argv[1:], cancel))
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
        finally:
            restore_signals()
            # Cancel any lingering background tasks before closing the event loop.
            pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
            for task in pending:
                task.cancel()
            if pending:
                loop.run_until_complete(asyncio.gather(*pending, return_exceptions=True))
    finally:
        loop.close()


if __name__ == "__main__":
    raise SystemExit(main())
