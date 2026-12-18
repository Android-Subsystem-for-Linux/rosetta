"""AndroidJUnitRunner instrumentation runner and JUnit OK verification."""

from __future__ import annotations

import os
import re
from pathlib import Path

from ..core.context import DeviceContext

TEST_PACKAGE = "com.github.asl.rosetta.test"
JUNIT_OK_RE = re.compile(r"(?m)^OK \([1-9][0-9]* tests?\)\s*$")


def verify_junit_ok(log_path: str) -> None:
    content = Path(log_path).read_text(encoding="utf-8", errors="replace")
    if not JUNIT_OK_RE.search(content):
        raise RuntimeError(f"JUnit did not report a passing test, see {log_path}")


def run_instrument(ctx: DeviceContext, target_class: str) -> None:
    if not ctx.serial or not target_class:
        raise ValueError("instrument requires --serial and one JUnit class or method")
    adb = ctx.new_adb()
    log_path = os.path.join(ctx.report, "instrumentation.log")
    code = adb.run_logged(
        [
            "am",
            "instrument",
            "-w",
            "-e",
            "class",
            target_class,
            f"{TEST_PACKAGE}/androidx.test.runner.AndroidJUnitRunner",
        ],
        log_path,
    )
    if code != 0:
        raise RuntimeError(f"instrumentation exited with status {code}, see {log_path}")
    verify_junit_ok(log_path)
