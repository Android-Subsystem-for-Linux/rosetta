"""Test runner entrypoint for `devtools-tests` Fat APE."""

from __future__ import annotations

import os

os.environ.setdefault("PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION", "python")
os.environ.setdefault("MULTIDICT_NO_EXTENSIONS", "1")

import signal
import sys
import unittest

from . import (
    test_ape_packaging,
    test_cli,
    test_h2_docker,
    test_runtime_net,
    test_session_metrics,
    test_spec_statefile,
)


def main() -> int:
    if hasattr(signal, "SIGPIPE"):
        signal.signal(signal.SIGPIPE, signal.SIG_IGN)

    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    for mod in (
        test_cli,
        test_spec_statefile,
        test_runtime_net,
        test_h2_docker,
        test_session_metrics,
        test_ape_packaging,
    ):
        suite.addTests(loader.loadTestsFromModule(mod))

    runner = unittest.TextTestRunner(stream=sys.stdout, verbosity=2)
    result = runner.run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
